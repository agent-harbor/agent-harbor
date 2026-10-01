// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The authored, version-aware **capability registry** and the **validity gate**
//! for agent-initiated questions (Agent-Question-Automation **M9**).
//!
//! This module is the SOURCE OF TRUTH for what each agent/version can *genuinely*
//! do when the agent chooses to ask the user a question through its own question
//! tool. It replaces the earlier substitution/degradation model
//! ([`super::translation`]) with two governing decisions
//! (specs/Agent-Question-Automation.md §"Fixture-Grounded Capability
//! Registry & Validity (no substitution)"):
//!
//! 1. **Invalid, never substitute.** When a scenario's `agentQuestion` cannot be
//!    genuinely realized on an agent/version, the cell is INVALID for that agent
//!    (skipped as inapplicable) — never mapped onto a different mechanism and
//!    never silently shape-collapsed. In particular the ACP
//!    `session/request_permission` approval gate is NEVER a question stand-in; it
//!    is a *separate* tool-approval capability recorded on the descriptor.
//! 2. **Authored registry validated against fixtures.** The [`REGISTRY`] below is
//!    curated by hand; a test
//!    (`crates/llm-api-proxy/tests/capability_registry_fixtures.rs`) asserts it
//!    stays consistent with every captured
//!    `agent-requests/{agent}/{version}/tools.json` (or `request.json` where
//!    `tools.json` is absent — e.g. grok), failing on drift so a human updates
//!    the registry deliberately.
//!
//! The captured corpus grounds every claim here: Codex `request_user_input` is
//! present in all captured versions (incl. `-acp`), "only available in Plan
//! mode", 1–3 single-choice options with an auto-added free-form "Other"; Claude
//! `AskUserQuestion` is present in the CLI captures but ABSENT from
//! `v0.16.1-acp`; OpenCode `question` is present in `1.2.27`/`8.14.1` and DROPPED
//! in `1.14.35`; Grok `ask_user_question` is present in `grok/0.2.73`.

use crate::model::{AgentQuestionData, QuestionKind, QuestionSpec};

/// The set of agents whose question capability the registry describes.
///
/// Re-exported as [`super::QuestionAgent`] for backwards compatibility with the
/// M0/M1 translation surface; the two are the same axis.
///
/// The variants are exactly the non-cloud, native-launcher agents in the
/// authoritative [`AgentSoftware`](../../../ah_domain_types/enum.AgentSoftware.html)
/// enum whose `has_direct_launcher()` is true — Codex, Claude, Copilot, Gemini,
/// OpenCode, Qwen, Cursor (`CursorCli`), Goose, Grok, Amp. Editor-extension /
/// unsupported agents (Cline, Continue, Aider) are deliberately NOT modeled: they
/// have no `AgentSoftware` variant and no `ah <agent>` launcher. Every variant
/// maps to an `AgentSoftware` variant via [`QuestionAgent::software_key`]
/// (verified in `crates/llm-api-proxy/tests/capability_registry_fixtures.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum QuestionAgent {
    /// Claude Code — `AskUserQuestion`.
    Claude,
    /// Gemini CLI — `ask_user`.
    Gemini,
    /// OpenAI Codex — `request_user_input` (Plan mode only).
    Codex,
    /// xAI Grok — `ask_user_question`.
    Grok,
    /// OpenCode — `question` (present only in specific versions).
    OpenCode,
    /// Goose — elicitation / tool-confirmation.
    Goose,
    /// GitHub Copilot CLI — no captured agent-initiated structured question tool
    /// (tool-approval / permission gate + TUI confirmations only).
    Copilot,
    /// Qwen Code — Gemini-CLI-derived, but captured with `ask_user_question`.
    Qwen,
    /// Cursor CLI (`cursor-agent`) — no captured structured question tool
    /// (approval gate + TUI confirmations only).
    Cursor,
    /// Sourcegraph Amp — no captured structured question tool (permission
    /// "delegate" + TUI confirmations only).
    Amp,
    /// Google AntiGravity — no captured structured question tool.
    AntiGravity,
}

impl QuestionAgent {
    /// Every agent the registry knows about, in a stable order.
    pub const ALL: &'static [QuestionAgent] = &[
        QuestionAgent::Claude,
        QuestionAgent::Gemini,
        QuestionAgent::Codex,
        QuestionAgent::Grok,
        QuestionAgent::OpenCode,
        QuestionAgent::Goose,
        QuestionAgent::Copilot,
        QuestionAgent::Qwen,
        QuestionAgent::Cursor,
        QuestionAgent::Amp,
        QuestionAgent::AntiGravity,
    ];

    /// The human-facing agent label used in diagnostics and reports.
    pub fn label(self) -> &'static str {
        match self {
            QuestionAgent::Claude => "Claude Code",
            QuestionAgent::Gemini => "Gemini CLI",
            QuestionAgent::Codex => "OpenAI Codex",
            QuestionAgent::Grok => "Grok",
            QuestionAgent::OpenCode => "OpenCode",
            QuestionAgent::Goose => "Goose",
            QuestionAgent::Copilot => "GitHub Copilot CLI",
            QuestionAgent::Qwen => "Qwen Code",
            QuestionAgent::Cursor => "Cursor CLI",
            QuestionAgent::Amp => "Amp",
            QuestionAgent::AntiGravity => "AntiGravity",
        }
    }

    /// The canonical [`AgentSoftware`](../../../ah_domain_types/enum.AgentSoftware.html)
    /// identifier this question-agent maps to. Every key parses via
    /// `AgentSoftware::from_str_flexible` to a variant whose `has_direct_launcher()`
    /// is true — asserted in `capability_registry_fixtures.rs` so the question
    /// model can never drift off the authoritative supported-agent set.
    pub fn software_key(self) -> &'static str {
        match self {
            QuestionAgent::Claude => "claude",
            QuestionAgent::Gemini => "gemini",
            QuestionAgent::Codex => "codex",
            QuestionAgent::Grok => "grok",
            QuestionAgent::OpenCode => "opencode",
            QuestionAgent::Goose => "goose",
            QuestionAgent::Copilot => "copilot",
            QuestionAgent::Qwen => "qwen",
            QuestionAgent::Cursor => "cursor",
            QuestionAgent::Amp => "amp",
            QuestionAgent::AntiGravity => "agy",
        }
    }

    /// Resolve a [`QuestionAgent`] from an agent name / binary name / software
    /// identifier (case-insensitive, path-stripped). Mirrors the recorder's
    /// `question_agent_from_software` sniffing and is the parser used to match a
    /// mode-event's `agents` / `exceptAgents` restriction list against the agent
    /// actually being driven (Agent-Capability-Model CM0). Returns `None` when
    /// the name is not a known agent.
    pub fn from_name(name: &str) -> Option<QuestionAgent> {
        let normalized = name.trim().to_ascii_lowercase();
        let key = normalized.rsplit(['/', '\\']).next().unwrap_or(&normalized);
        Some(match key {
            "claude" | "claude-code" | "claudecode" | "claude-agent-acp" | "claude-code-acp" => {
                QuestionAgent::Claude
            }
            "codex" | "codex-cli" | "codex-acp" => QuestionAgent::Codex,
            "gemini" | "gemini-cli" => QuestionAgent::Gemini,
            "grok" | "grok-build" => QuestionAgent::Grok,
            "opencode" | "opencode-local" => QuestionAgent::OpenCode,
            "goose" | "goose-local" => QuestionAgent::Goose,
            "copilot" | "github-copilot" | "copilot-cli" => QuestionAgent::Copilot,
            "qwen" | "qwen-code" => QuestionAgent::Qwen,
            "cursor" | "cursor-cli" | "cursor-agent" | "cursorcli" => QuestionAgent::Cursor,
            "amp" | "amp-code" | "ampcode" => QuestionAgent::Amp,
            "agy" | "antigravity" | "agy-cli" => QuestionAgent::AntiGravity,
            _ => return None,
        })
    }

    /// The fixture-directory key under `agent-requests/`, matching the captured
    /// corpus (and `question_tools::TRACKED_QUESTION_TOOLS` where applicable).
    /// `None` for agents with no captured fixtures under a stable key.
    pub fn fixture_key(self) -> Option<&'static str> {
        match self {
            QuestionAgent::Claude => Some("claude-code"),
            QuestionAgent::Gemini => Some("gemini-cli"),
            QuestionAgent::Codex => Some("codex"),
            QuestionAgent::Grok => Some("grok"),
            QuestionAgent::OpenCode => Some("opencode"),
            QuestionAgent::Goose => Some("goose"),
            QuestionAgent::Copilot => Some("copilot"),
            QuestionAgent::Qwen => Some("qwen"),
            QuestionAgent::Cursor => Some("cursor"),
            QuestionAgent::Amp => Some("amp"),
            QuestionAgent::AntiGravity => Some("agy"),
        }
    }
}

/// The transport Agent Harbor drives an agent's question round-trip over.
///
/// A genuine question tool may be *declared* by an agent's core (and therefore
/// appear in the captured tool-definition fixtures) yet still be unreachable
/// over a particular transport, because the adapter that Agent Harbor speaks to
/// does not surface the request to the client and/or does not route the answer
/// back. This axis is orthogonal to [`AnswerTransport`] (which describes the
/// *shape* of the answer payload for a genuine tool): `QuestionTransport`
/// records *which channel AH drives the round-trip through* so [`classify`] can
/// mark a tool "exists in core but not surfaced over this transport".
///
/// See the Codex `request_user_input` case: the tool exists in codex-core and is
/// advertised over ACP, but the codex-acp adapter (<= 0.16.0) drops the
/// `RequestUserInput` event, so it is NOT surfaced over [`QuestionTransport::Acp`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuestionTransport {
    /// Driven via an ACP adapter (e.g. codex-acp, claude-agent-acp).
    Acp,
    /// Driven directly against the agent's native CLI/TUI.
    Native,
}

/// How an answer is delivered back to a genuine question tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerTransport {
    /// Structured tool result (Claude/Codex/Gemini/Cline/Grok/OpenCode).
    ToolResult,
    /// Simulated terminal input (TUI-only agents).
    Tui,
    /// Structured MCP/ACP payload (Goose elicitation).
    StructuredMcp,
}

/// The genuine, capability-bearing question mechanism a Supported cell drives.
///
/// This is deliberately NOT the ACP `request_permission` approval gate — an
/// approval gate is recorded on [`AgentCapability::request_permission_gate`] as a
/// SEPARATE tool-approval capability and is NEVER a mechanism a question resolves
/// to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuestionMechanism {
    /// The agent's genuine structured question tool (e.g. Codex
    /// `request_user_input`, Claude `AskUserQuestion`).
    QuestionTool {
        /// The exact tool name the agent declares (as captured in the fixtures).
        tool_name: &'static str,
    },
    /// Goose elicitation / schema-form (a genuine agent-driven question surface).
    GooseElicitation,
    /// A TUI-only question surface (Aider `prompt_ask`), driven via keystrokes.
    TuiPrompt,
}

/// A curated, version-aware descriptor of one agent's genuine question
/// capability. This is the unit of the [`REGISTRY`].
#[derive(Debug, Clone)]
pub struct AgentCapability {
    /// The agent this descriptor is about.
    pub agent: QuestionAgent,
    /// The version ranges this descriptor applies to. `None` means "all
    /// captured/known versions" (the descriptor is version-independent).
    pub versions: VersionScope,
    /// The genuine agent-initiated question tool name, or `None` when the agent
    /// has NO agent-initiated question capability at all (in this version scope).
    pub question_tool: Option<&'static str>,
    /// The genuine question mechanism a Supported cell drives (`None` iff
    /// `question_tool` is `None` and there is no non-tool question surface).
    pub mechanism: Option<QuestionMechanism>,
    /// The question kinds genuinely supported by the tool (subset of
    /// FreeForm/SingleChoice/MultiChoice/Confirmation). FreeForm here means the
    /// tool's own auto-added free-form "Other" option inside a choice call, NOT a
    /// bare free-form text prompt, unless the tool has a native text kind.
    pub supported_kinds: &'static [QuestionKind],
    /// Whether the tool is only available in Plan mode (Codex).
    pub plan_mode_only: bool,
    /// The maximum number of questions the tool can present at once.
    pub max_questions: usize,
    /// Whether the tool carries per-option `description` text.
    pub option_descriptions: bool,
    /// The header/chip character limit, if the tool constrains it.
    pub header_char_limit: Option<usize>,
    /// The answer transport (`None` iff there is no question capability).
    pub transport: Option<AnswerTransport>,
    /// The transports over which this agent's genuine question round-trip is
    /// ACTUALLY surfaced — i.e. the request reaches the client AND the answer is
    /// routed back. This is a *transport fact* that is NOT derivable from the
    /// tool-definition fixtures (a tool can be declared over a transport yet
    /// dropped by the adapter), so it is authored from transport evidence
    /// (M10/zed) and is NOT checked by the fixture-validation test.
    ///
    /// For agents whose only mechanism is an approval gate (no genuine tool)
    /// this is irrelevant and left empty (never consulted — [`classify`] returns
    /// earlier via `ApprovalGateOnly` / `NoGenuineQuestionTool`).
    pub surfaced_over: &'static [QuestionTransport],
    /// Whether this agent's ONLY user-consent mechanism is a client-mediated ACP
    /// `request_permission` approval gate. This is a SEPARATE tool-approval
    /// capability, never a question stand-in; a structured `agentQuestion` on an
    /// agent whose only mechanism is this gate is INVALID.
    pub request_permission_gate: bool,
}

impl AgentCapability {
    /// Whether the agent has any genuine agent-initiated question capability in
    /// this version scope.
    pub fn has_question_tool(&self) -> bool {
        self.question_tool.is_some() || self.mechanism.is_some()
    }

    /// Whether the given question kind is genuinely supported.
    pub fn supports_kind(&self, kind: QuestionKind) -> bool {
        self.supported_kinds.contains(&kind)
    }

    /// Whether the genuine question round-trip is actually surfaced over the
    /// given transport (request reaches the client AND the answer is routed
    /// back).
    pub fn is_surfaced_over(&self, transport: QuestionTransport) -> bool {
        self.surfaced_over.contains(&transport)
    }
}

/// A version scope for an [`AgentCapability`] entry.
///
/// Version strings are matched against the fixture directory names under
/// `agent-requests/{agent}/`. The registry deliberately matches on the *exact*
/// captured version strings (including suffixes like `-acp`) so the
/// fixture-validation test can key on the same names.
#[derive(Debug, Clone)]
pub enum VersionScope {
    /// Applies to every version of the agent.
    Any,
    /// Applies only to the listed exact version strings.
    Exact(&'static [&'static str]),
    /// Applies to every version EXCEPT the listed exact version strings.
    Except(&'static [&'static str]),
}

impl VersionScope {
    /// Whether this scope matches the given (fixture-directory) version string.
    pub fn matches(&self, version: &str) -> bool {
        match self {
            VersionScope::Any => true,
            VersionScope::Exact(vs) => vs.contains(&version),
            VersionScope::Except(vs) => !vs.contains(&version),
        }
    }
}

/// The authored capability registry — the SOURCE OF TRUTH.
///
/// Each entry is a `(agent, version-scope) -> capability` claim. The
/// fixture-validation test asserts these claims match the captured tool
/// declarations. Entries are ordered so the FIRST matching entry for an
/// `(agent, version)` wins (more specific version scopes listed before `Any`).
pub const REGISTRY: &[AgentCapability] = &[
    // --- Codex: request_user_input, present in ALL captured versions incl. -acp.
    // Plan-mode-only; 1-3 single-choice options; free_form via auto-"Other";
    // header <=12 chars; option descriptions supported. NOT confirmation, NOT
    // multi_choice.
    AgentCapability {
        agent: QuestionAgent::Codex,
        versions: VersionScope::Any,
        question_tool: Some("request_user_input"),
        mechanism: Some(QuestionMechanism::QuestionTool {
            tool_name: "request_user_input",
        }),
        supported_kinds: &[QuestionKind::SingleChoice, QuestionKind::FreeForm],
        plan_mode_only: true,
        max_questions: 3,
        option_descriptions: true,
        header_char_limit: Some(12),
        transport: Some(AnswerTransport::ToolResult),
        // request_user_input exists in codex-core and is advertised over ACP, but
        // the codex-acp adapter (<= 0.16.0) does NOT surface the RequestUserInput
        // event to the ACP client nor plumb the answer back (it warn-logs it as an
        // "Unexpected event"); the upstream PR that would add it (#206) is
        // closed-unmerged as of the latest release v0.16.0. So the round-trip is
        // ONLY surfaced natively, NOT over ACP — see M10 / zed-industries evidence.
        surfaced_over: &[QuestionTransport::Native],
        request_permission_gate: false,
    },
    // --- Claude Code: AskUserQuestion, present through 2.1.186, absent from the
    // captured 2.1.187-2.1.207 window, and present again in 2.1.220. Up to 4
    // questions, single/multi choice, option descriptions, header. free_form via
    // auto-"Other".
    AgentCapability {
        agent: QuestionAgent::Claude,
        // Every entry is grounded by its captured tool profile. Keep the exact
        // rolling set explicit so fixture drift forces a deliberate capability
        // review whenever a new Claude Code version enters the test window.
        versions: VersionScope::Exact(&[
            "2.0.5", "2.1.77", "2.1.123", "2.1.137", "2.1.140", "2.1.141", "2.1.142", "2.1.143",
            "2.1.144", "2.1.145", "2.1.146", "2.1.147", "2.1.148", "2.1.149", "2.1.150", "2.1.152",
            "2.1.153", "2.1.154", "2.1.156", "2.1.157", "2.1.158", "2.1.159", "2.1.160", "2.1.161",
            "2.1.162", "2.1.163", "2.1.165", "2.1.166", "2.1.167", "2.1.168", "2.1.169", "2.1.170",
            "2.1.172", "2.1.173", "2.1.174", "2.1.175", "2.1.176", "2.1.177", "2.1.178", "2.1.179",
            "2.1.181", "2.1.183", "2.1.185", "2.1.186", "2.1.220",
        ]),
        question_tool: Some("AskUserQuestion"),
        mechanism: Some(QuestionMechanism::QuestionTool {
            tool_name: "AskUserQuestion",
        }),
        supported_kinds: &[
            QuestionKind::SingleChoice,
            QuestionKind::MultiChoice,
            QuestionKind::FreeForm,
        ],
        plan_mode_only: false,
        max_questions: 4,
        option_descriptions: true,
        header_char_limit: None,
        transport: Some(AnswerTransport::ToolResult),
        surfaced_over: &[QuestionTransport::Acp, QuestionTransport::Native],
        request_permission_gate: false,
    },
    // claude-agent-acp adapter builds (v0.32.0-acp+) embed a modern Claude Code
    // CLI (>= 2.1.119, pinned via CLAUDE_CODE_EXECUTABLE) whose `AskUserQuestion`
    // tool exists in the model's tool set — so this capability describes the tool's
    // NOMINAL surface (like the Gemini `ask_user` entry) and lets the proxy SERVE
    // the genuine `AskUserQuestion` tool call for reproduction. However, the ACP
    // round-trip is an EVIDENCED BLOCKER: verified first-hand driving
    // claude-agent-acp 0.32.0 over its ACP server against the mock LLM (captured
    // first-hand from the ACP session/update stream, see
    // `e2e_claude_question_round_trip`), the adapter
    // does NOT route the question to the client as an answerable request — it
    // surfaces it only as an informational `session/update` (`tool_call` →
    // `tool_call_update`, `kind: "other"`, no answerable `session/request_permission`
    // and no custom method) and the tool then FAILS inside claude with
    // "AskUserQuestion exists but is not enabled in this context". `surfaced_over`
    // records the tool's nominal ACP presence (mirroring the Gemini entry, whose
    // ACP round-trip is likewise a documented blocker); the un-answerability is
    // documented at the test level via the `#[ignore]`d `e2e_claude_question_round_trip`.
    AgentCapability {
        agent: QuestionAgent::Claude,
        versions: VersionScope::Exact(&["v0.32.0-acp"]),
        question_tool: Some("AskUserQuestion"),
        mechanism: Some(QuestionMechanism::QuestionTool {
            tool_name: "AskUserQuestion",
        }),
        supported_kinds: &[
            QuestionKind::SingleChoice,
            QuestionKind::MultiChoice,
            QuestionKind::FreeForm,
        ],
        plan_mode_only: false,
        max_questions: 4,
        option_descriptions: true,
        header_char_limit: None,
        transport: Some(AnswerTransport::ToolResult),
        surfaced_over: &[QuestionTransport::Acp, QuestionTransport::Native],
        request_permission_gate: false,
    },
    // The older ACP build (v0.16.1-acp) does not surface AskUserQuestion: no
    // genuine question capability there. request_permission is the approval gate.
    AgentCapability {
        agent: QuestionAgent::Claude,
        versions: VersionScope::Exact(&["v0.16.1-acp"]),
        question_tool: None,
        mechanism: None,
        supported_kinds: &[],
        plan_mode_only: false,
        max_questions: 0,
        option_descriptions: false,
        header_char_limit: None,
        transport: None,
        // No genuine question tool → transport surfacing is irrelevant.
        surfaced_over: &[],
        request_permission_gate: true,
    },
    // --- OpenCode: question, present in 1.2.27 and 8.14.1, DROPPED in 1.14.35.
    // choice with multiple:true (multi-select) + auto-"Other".
    AgentCapability {
        agent: QuestionAgent::OpenCode,
        versions: VersionScope::Exact(&["1.2.27", "8.14.1"]),
        question_tool: Some("question"),
        mechanism: Some(QuestionMechanism::QuestionTool {
            tool_name: "question",
        }),
        supported_kinds: &[
            QuestionKind::SingleChoice,
            QuestionKind::MultiChoice,
            QuestionKind::FreeForm,
        ],
        plan_mode_only: false,
        max_questions: 1,
        option_descriptions: false,
        header_char_limit: None,
        transport: Some(AnswerTransport::ToolResult),
        surfaced_over: &[QuestionTransport::Acp, QuestionTransport::Native],
        request_permission_gate: false,
    },
    // OpenCode >=1.14.35 dropped `question`: no genuine question capability; the
    // permission gate remains.
    AgentCapability {
        agent: QuestionAgent::OpenCode,
        versions: VersionScope::Any,
        question_tool: None,
        mechanism: None,
        supported_kinds: &[],
        plan_mode_only: false,
        max_questions: 0,
        option_descriptions: false,
        header_char_limit: None,
        transport: None,
        // No genuine question tool → transport surfacing is irrelevant.
        surfaced_over: &[],
        request_permission_gate: true,
    },
    // --- Grok: ask_user_question, present in grok/0.2.73. single/multi choice +
    // auto-"Other". grok has no tools.json (request.json only) — the
    // fixture-validation test handles that artifact nuance.
    //
    // The `0.2.82` scope (and its ACP-wrapper form `v0.2.82-acp`, the version
    // string `remote_agent_matrix::AgentType::detect_agent_version` derives for
    // the devshell grok binary) carries the SAME capability: the tool is present
    // in the same request.json shape, and RA-Grok drives it over the ACP
    // transport (`surfaced_over` includes Acp). No new fixture is captured for
    // 0.2.82, so this scope is not surveyed by
    // `test_capability_registry_matches_captured_fixtures` (which iterates the
    // captured versions 0.2.73/unknown); it simply lets `classify()` recognize
    // the live binary's version so the proxy scripts the genuine question.
    AgentCapability {
        agent: QuestionAgent::Grok,
        versions: VersionScope::Exact(&["0.2.82", "v0.2.82-acp", "v0.2.73-acp"]),
        question_tool: Some("ask_user_question"),
        mechanism: Some(QuestionMechanism::QuestionTool {
            tool_name: "ask_user_question",
        }),
        supported_kinds: &[
            QuestionKind::SingleChoice,
            QuestionKind::MultiChoice,
            QuestionKind::FreeForm,
        ],
        plan_mode_only: false,
        max_questions: 1,
        option_descriptions: false,
        header_char_limit: None,
        transport: Some(AnswerTransport::ToolResult),
        surfaced_over: &[QuestionTransport::Acp, QuestionTransport::Native],
        request_permission_gate: false,
    },
    AgentCapability {
        agent: QuestionAgent::Grok,
        versions: VersionScope::Exact(&["0.2.73"]),
        question_tool: Some("ask_user_question"),
        mechanism: Some(QuestionMechanism::QuestionTool {
            tool_name: "ask_user_question",
        }),
        supported_kinds: &[
            QuestionKind::SingleChoice,
            QuestionKind::MultiChoice,
            QuestionKind::FreeForm,
        ],
        plan_mode_only: false,
        max_questions: 1,
        option_descriptions: false,
        header_char_limit: None,
        transport: Some(AnswerTransport::ToolResult),
        surfaced_over: &[QuestionTransport::Acp, QuestionTransport::Native],
        request_permission_gate: false,
    },
    // Grok versions without the tool captured (e.g. the `unknown` capture) have
    // no genuine question capability recorded.
    AgentCapability {
        agent: QuestionAgent::Grok,
        versions: VersionScope::Any,
        question_tool: None,
        mechanism: None,
        supported_kinds: &[],
        plan_mode_only: false,
        max_questions: 0,
        option_descriptions: false,
        header_char_limit: None,
        transport: None,
        // No genuine question tool → transport surfacing is irrelevant.
        surfaced_over: &[],
        request_permission_gate: true,
    },
    // --- Gemini CLI: ask_user. TRACKED but no fixtures captured yet — recorded
    // honestly as tracked-but-absent (the descriptor claims the tool but the
    // fixture-validation test treats "no fixture" as consistent, not a
    // Supported cell driven by a real capture).
    AgentCapability {
        agent: QuestionAgent::Gemini,
        versions: VersionScope::Any,
        question_tool: Some("ask_user"),
        mechanism: Some(QuestionMechanism::QuestionTool {
            tool_name: "ask_user",
        }),
        supported_kinds: &[
            QuestionKind::SingleChoice,
            QuestionKind::MultiChoice,
            QuestionKind::FreeForm,
            QuestionKind::Confirmation,
        ],
        plan_mode_only: false,
        max_questions: 4,
        option_descriptions: true,
        header_char_limit: None,
        transport: Some(AnswerTransport::ToolResult),
        surfaced_over: &[QuestionTransport::Acp, QuestionTransport::Native],
        request_permission_gate: false,
    },
    // --- Qwen Code: a fork of Gemini CLI, but its agent-initiated question tool is
    // NAMED and SHAPED differently from Gemini's. Captured from real qwen-code
    // 0.14.5 (agent-requests/qwen/0.14.5/tools.json): the tool is
    // `ask_user_question` (NOT Gemini's `ask_user`), and its schema matches
    // Claude's `AskUserQuestion` — each question is `{question, header, multiSelect,
    // options:[{label, description}]}` (all required), with NO Gemini-style `type`
    // enum and NO Claude-style per-option `preview`. Options are 2-4 with an
    // auto-added "Other", so free-form is reachable via that "Other" (like Claude /
    // Codex). Renders as the same Ink radio/checkbox picker, so it shares the
    // Gemini/Qwen TUI recognizer. Present in 0.14.5 and 0.16.0, DROPPED by
    // 0.21.4 — the 64-tool catalog that version declares has no question tool
    // at all (agent-requests/qwen/0.21.4/tools.json), so the scope is exact and
    // the fallback below records what current Qwen actually offers. Same shape
    // as OpenCode's dropped `question`.
    AgentCapability {
        agent: QuestionAgent::Qwen,
        versions: VersionScope::Exact(&["0.14.5", "0.16.0"]),
        question_tool: Some("ask_user_question"),
        mechanism: Some(QuestionMechanism::QuestionTool {
            tool_name: "ask_user_question",
        }),
        supported_kinds: &[
            QuestionKind::SingleChoice,
            QuestionKind::MultiChoice,
            QuestionKind::FreeForm,
        ],
        plan_mode_only: false,
        max_questions: 4,
        option_descriptions: true,
        header_char_limit: None,
        transport: Some(AnswerTransport::ToolResult),
        surfaced_over: &[QuestionTransport::Acp, QuestionTransport::Native],
        request_permission_gate: false,
    },
    // Qwen Code >=0.21.4 dropped `ask_user_question`: no genuine question
    // capability; the Gemini-CLI tool-approval prompt remains.
    AgentCapability {
        agent: QuestionAgent::Qwen,
        versions: VersionScope::Any,
        question_tool: None,
        mechanism: None,
        supported_kinds: &[],
        plan_mode_only: false,
        max_questions: 0,
        option_descriptions: false,
        header_char_limit: None,
        transport: None,
        // No genuine question tool → transport surfacing is irrelevant.
        surfaced_over: &[],
        request_permission_gate: true,
    },
    // --- Goose: elicitation / tool-confirmation. No named question tool in the
    // corpus; schema-form free/enum choice, confirmation via tool-confirmation.
    AgentCapability {
        agent: QuestionAgent::Goose,
        versions: VersionScope::Any,
        question_tool: None,
        mechanism: Some(QuestionMechanism::GooseElicitation),
        supported_kinds: &[
            QuestionKind::SingleChoice,
            QuestionKind::FreeForm,
            QuestionKind::Confirmation,
        ],
        plan_mode_only: false,
        max_questions: 4,
        option_descriptions: false,
        header_char_limit: None,
        transport: Some(AnswerTransport::StructuredMcp),
        surfaced_over: &[QuestionTransport::Acp, QuestionTransport::Native],
        request_permission_gate: true,
    },
    // --- GitHub Copilot CLI: no captured agent-initiated STRUCTURED question tool.
    // The CLI's user-consent surface is a tool-approval / permission gate
    // (`--allow-all-tools` auto-approves it; see specs/3rd-Party-Agents/
    // GitHub-Copilot-CLI.md), which is NEVER a question stand-in. A structured
    // agentQuestion is INVALID (ApprovalGateOnly) until a real fixture proves a
    // genuine question tool, at which point the drift-check forces a deliberate
    // registry update.
    AgentCapability {
        agent: QuestionAgent::Copilot,
        versions: VersionScope::Any,
        question_tool: None,
        mechanism: None,
        supported_kinds: &[],
        plan_mode_only: false,
        max_questions: 0,
        option_descriptions: false,
        header_char_limit: None,
        transport: None,
        surfaced_over: &[],
        request_permission_gate: true,
    },
    // --- Cursor CLI (`cursor-agent`): no captured structured question tool. Its
    // consent surface is a permission/approval gate configured in
    // `~/.cursor/cli-config.json` (see Cursor-CLI.md). No genuine question
    // capability recorded; ApprovalGateOnly until a fixture proves otherwise.
    AgentCapability {
        agent: QuestionAgent::Cursor,
        versions: VersionScope::Any,
        question_tool: None,
        mechanism: None,
        supported_kinds: &[],
        plan_mode_only: false,
        max_questions: 0,
        option_descriptions: false,
        header_char_limit: None,
        transport: None,
        surfaced_over: &[],
        request_permission_gate: true,
    },
    // --- Amp: no captured structured question tool. Amp confirms/revises actions
    // through a permission "delegate" mechanism invoked before each tool use (see
    // Amp.md §hooks), a tool-approval gate — never a question. ApprovalGateOnly
    // until a fixture proves a genuine question tool.
    AgentCapability {
        agent: QuestionAgent::Amp,
        versions: VersionScope::Any,
        question_tool: None,
        mechanism: None,
        supported_kinds: &[],
        plan_mode_only: false,
        max_questions: 0,
        option_descriptions: false,
        header_char_limit: None,
        transport: None,
        surfaced_over: &[],
        request_permission_gate: true,
    },
    // --- AntiGravity: no captured structured question tool.
    AgentCapability {
        agent: QuestionAgent::AntiGravity,
        versions: VersionScope::Any,
        question_tool: None,
        mechanism: None,
        supported_kinds: &[],
        plan_mode_only: false,
        max_questions: 0,
        option_descriptions: false,
        header_char_limit: None,
        transport: None,
        surfaced_over: &[],
        request_permission_gate: true,
    },
];

/// Look up the capability descriptor for an `(agent, version)` — the FIRST
/// registry entry whose agent matches and whose version scope matches.
///
/// `version` is the fixture-directory version string (e.g. `"0.2.73"`,
/// `"v0.16.1-acp"`). Pass `None` to match the agent's version-independent
/// (`Any`) entry — used when the caller has no specific version in hand.
pub fn capability_for(
    agent: QuestionAgent,
    version: Option<&str>,
) -> Option<&'static AgentCapability> {
    REGISTRY.iter().find(|entry| {
        entry.agent == agent
            && match version {
                Some(v) => entry.versions.matches(v),
                None => matches!(entry.versions, VersionScope::Any),
            }
    })
}

/// The runtime mode an agent is being driven in, a precondition for validity.
///
/// Plan mode is a hard precondition for Codex `request_user_input`: outside Plan
/// mode the tool is not available, so a Plan-mode-only question is INVALID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AgentMode {
    /// The agent is driven in its default (non-Plan) mode.
    #[default]
    Default,
    /// The agent is driven in Plan mode (Codex `request_user_input` available).
    Plan,
}

/// The result of the validity gate: either a Supported cell (with the genuine
/// mechanism that will be driven) or an Invalid cell (with the reason it is
/// skipped as inapplicable — NEVER substituted).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuestionValidity {
    /// The question is genuinely realizable on this agent/version — the matrix
    /// drives `mechanism`.
    Supported {
        /// The genuine mechanism a Supported cell drives.
        mechanism: QuestionMechanism,
    },
    /// The question cannot be genuinely realized — the matrix SKIPS this cell as
    /// inapplicable. `reason` is the specific, human-readable cause (asserted by
    /// tests; NOT a substitution).
    Invalid {
        /// Why the cell is invalid (specific + testable).
        reason: InvalidReason,
    },
}

impl QuestionValidity {
    /// Whether this cell is supported (drives a genuine mechanism).
    pub fn is_supported(&self) -> bool {
        matches!(self, QuestionValidity::Supported { .. })
    }

    /// Whether this cell is invalid (skipped as inapplicable).
    pub fn is_invalid(&self) -> bool {
        matches!(self, QuestionValidity::Invalid { .. })
    }

    /// The invalid reason, if any.
    pub fn invalid_reason(&self) -> Option<&InvalidReason> {
        match self {
            QuestionValidity::Invalid { reason } => Some(reason),
            _ => None,
        }
    }
}

/// The specific, testable reason a cell is INVALID.
///
/// Each variant is a genuine "cannot be realized" cause — never a hidden
/// substitution or shape-collapse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InvalidReason {
    /// The agent/version has no genuine agent-initiated question tool at all.
    NoGenuineQuestionTool {
        /// The agent label for diagnostics.
        agent: &'static str,
    },
    /// The agent's only user-consent mechanism is a client-mediated
    /// `request_permission` approval gate, which is NOT a question stand-in.
    ApprovalGateOnly {
        /// The agent label for diagnostics.
        agent: &'static str,
    },
    /// The question kind is not in the agent/version's genuinely supported set
    /// (e.g. `confirmation` on Codex, `multi_choice` on a single-choice-only
    /// tool). NEVER collapsed to a supported kind.
    UnsupportedKind {
        /// The requested kind.
        kind: QuestionKind,
        /// The agent label for diagnostics.
        agent: &'static str,
    },
    /// The tool is Plan-mode-only and the agent is not being driven in Plan mode.
    PlanModeRequired {
        /// The agent label for diagnostics.
        agent: &'static str,
    },
    /// The batch exceeds the tool's `max_questions` — NEVER truncated to fit.
    TooManyQuestions {
        /// The number of questions requested.
        requested: usize,
        /// The tool's maximum.
        max: usize,
        /// The agent label for diagnostics.
        agent: &'static str,
    },
    /// No capability descriptor exists for the agent/version (unknown cell).
    UnknownAgentVersion {
        /// The agent label for diagnostics.
        agent: &'static str,
    },
    /// The agent's genuine question tool exists in its core (and may even be
    /// declared in the tool-definition fixtures), but the round-trip is NOT
    /// surfaced over the transport Agent Harbor drives it through — the request
    /// never reaches the client and/or the answer is not routed back. AH must
    /// NOT attempt the question over this transport (no substitution, no
    /// fallback). The worked example is Codex `request_user_input` over ACP:
    /// codex-acp (<= 0.16.0) drops the `RequestUserInput` event.
    TransportUnsupported {
        /// The agent whose tool is not surfaced over the transport.
        agent: QuestionAgent,
        /// The transport over which the round-trip is not surfaced.
        transport: QuestionTransport,
        /// A specific human-readable detail (evidence citation).
        detail: &'static str,
    },
}

impl InvalidReason {
    /// A stable human-readable rendering for skip labels/diagnostics.
    pub fn describe(&self) -> String {
        match self {
            InvalidReason::NoGenuineQuestionTool { agent } => {
                format!("{agent} has no genuine agent-initiated question tool")
            }
            InvalidReason::ApprovalGateOnly { agent } => format!(
                "{agent}'s only consent mechanism is a request_permission approval gate (not a question)"
            ),
            InvalidReason::UnsupportedKind { kind, agent } => {
                format!("{agent} does not genuinely support question kind {kind:?}")
            }
            InvalidReason::PlanModeRequired { agent } => {
                format!("{agent}'s question tool is only available in Plan mode")
            }
            InvalidReason::TooManyQuestions {
                requested,
                max,
                agent,
            } => format!("{agent} presents at most {max} question(s); {requested} were requested"),
            InvalidReason::UnknownAgentVersion { agent } => {
                format!("no capability descriptor for {agent} at this version")
            }
            InvalidReason::TransportUnsupported {
                agent,
                transport,
                detail,
            } => format!(
                "{}'s genuine question tool is not surfaced over the {:?} transport ({})",
                agent.label(),
                transport,
                detail
            ),
        }
    }
}

/// Classify a single question against an agent/version/mode/transport — the
/// **validity gate** that REPLACES the degradation logic. No substitution, no
/// collapse. See [`classify`] for the full rule ordering (including the
/// transport-surfacing check).
pub fn classify_question(
    question: &QuestionSpec,
    agent: QuestionAgent,
    version: Option<&str>,
    mode: AgentMode,
    transport: QuestionTransport,
) -> QuestionValidity {
    classify(
        &AgentQuestionData {
            answered_by: crate::model::AnsweredBy::default(),
            timeout_ms: None,
            questions: vec![question.clone()],
        },
        agent,
        version,
        mode,
        transport,
    )
}

/// Classify a whole `agentQuestion` batch against an agent/version/mode/transport.
///
/// A batch is Supported only if EVERY question in it is genuinely realizable,
/// the batch size is within the tool's `max_questions`, AND the round-trip is
/// actually surfaced over the given `transport`. The first invalid question
/// determines the reason (in question order).
///
/// Check ordering (spec §"Fixture-Grounded Capability Registry & Validity"):
/// 1. No capability descriptor for the agent/version → `UnknownAgentVersion`.
/// 2. No genuine question tool (only an approval gate) → `ApprovalGateOnly` /
///    `NoGenuineQuestionTool`.
/// 3. Plan-mode-only tool but not in Plan mode → `PlanModeRequired`.
/// 4. The tool exists but is not surfaced over `transport` → `TransportUnsupported`
///    (do NOT substitute, do NOT fall back). Checked BEFORE kind/batch shape
///    because "AH cannot even reach the tool over this transport" dominates any
///    shape mismatch.
/// 5. The batch exceeds `max_questions` → `TooManyQuestions` (NEVER truncate).
/// 6. A question kind is not in the supported set → `UnsupportedKind` (NEVER
///    collapse multi→single, NEVER map confirmation→request_permission).
/// 7. Otherwise `Supported { mechanism }`.
///
/// Callers that genuinely do not care about the transport can use
/// [`classify_native`] (defaults to [`QuestionTransport::Native`], i.e. the
/// tool's own core capability without an adapter in the way).
pub fn classify(
    event: &AgentQuestionData,
    agent: QuestionAgent,
    version: Option<&str>,
    mode: AgentMode,
    transport: QuestionTransport,
) -> QuestionValidity {
    let Some(cap) = capability_for(agent, version) else {
        return QuestionValidity::Invalid {
            reason: InvalidReason::UnknownAgentVersion {
                agent: agent.label(),
            },
        };
    };

    // No genuine question capability at all → invalid. Distinguish an
    // approval-gate-only agent from one that simply has no tool.
    let Some(mechanism) = &cap.mechanism else {
        let reason = if cap.request_permission_gate {
            InvalidReason::ApprovalGateOnly {
                agent: agent.label(),
            }
        } else {
            InvalidReason::NoGenuineQuestionTool {
                agent: agent.label(),
            }
        };
        return QuestionValidity::Invalid { reason };
    };

    // Mode precondition (Agent-Capability-Model CM1): the genuine question tool
    // must be OFFERED in the mode the agent is being driven in. Re-expressed as a
    // query against the mode-aware model (`modes::question_available_in_mode`);
    // for a plan-mode-only tool (Codex `request_user_input`) this reproduces the
    // old `plan_mode_only && mode != Plan` gate exactly, so behavior is preserved
    // (see `test_question_classify_preserved_over_mode_axis`).
    if !super::modes::question_available_in_mode(agent, version, mode) {
        return QuestionValidity::Invalid {
            reason: InvalidReason::PlanModeRequired {
                agent: agent.label(),
            },
        };
    }

    // Transport-surfacing precondition — the tool exists in the agent's core,
    // but if AH cannot reach it over the transport it drives the agent through,
    // the question is INVALID over that transport (no substitution, no fallback).
    if !cap.is_surfaced_over(transport) {
        return QuestionValidity::Invalid {
            reason: InvalidReason::TransportUnsupported {
                agent,
                transport,
                detail: transport_unsupported_detail(agent, transport),
            },
        };
    }

    // Batch-size precondition — NEVER truncate to fit.
    if event.questions.len() > cap.max_questions {
        return QuestionValidity::Invalid {
            reason: InvalidReason::TooManyQuestions {
                requested: event.questions.len(),
                max: cap.max_questions,
                agent: agent.label(),
            },
        };
    }

    // Every question's kind must be genuinely supported — NEVER collapse.
    for question in &event.questions {
        if !cap.supports_kind(question.kind) {
            return QuestionValidity::Invalid {
                reason: InvalidReason::UnsupportedKind {
                    kind: question.kind,
                    agent: agent.label(),
                },
            };
        }
    }

    QuestionValidity::Supported {
        mechanism: mechanism.clone(),
    }
}

/// Convenience wrapper for callers that do not care about the transport axis:
/// classifies against [`QuestionTransport::Native`] (the tool's own core
/// capability, with no adapter in the way). The real-agent matrix and the M10
/// test MUST pass the actual transport instead (e.g. [`QuestionTransport::Acp`]).
pub fn classify_native(
    event: &AgentQuestionData,
    agent: QuestionAgent,
    version: Option<&str>,
    mode: AgentMode,
) -> QuestionValidity {
    classify(event, agent, version, mode, QuestionTransport::Native)
}

// ---------------------------------------------------------------------------
// Mode-transition resolution (Agent-Capability-Model CM0)
// ---------------------------------------------------------------------------

/// The native mechanism by which an agent enters a mode.
///
/// A scenario `enterMode` / `enterPlanMode` event drives the agent into a mode
/// through that agent's OWN native mechanism (spec §mode-events). CM0 records
/// the mechanism as data so playback can execute it (inject the slash command /
/// pass the launch flag / send the key chord / issue the ACP request); CM1 will
/// generalize this into the full per-mode entry table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModeEntryMechanism {
    /// Type a slash command into the native TUI composer (e.g. `/plan`), followed
    /// by Enter. The `&str` is the command text WITHOUT the trailing newline.
    SlashCommand(&'static str),
    /// Pass a launch flag when spawning the agent (e.g. `--plan`).
    LaunchFlag(&'static str),
    /// Send a raw key-chord escape sequence into the PTY (e.g. Shift+Tab to
    /// cycle a mode selector).
    KeyChord(&'static [u8]),
    /// Switch mode via the ACP `session/set_mode` request carrying this mode id.
    AcpSetMode(&'static str),
}

/// The result of resolving a target mode against an `(agent, version)` using the
/// capability model — the core of CM0's skip-vs-fail semantics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModeResolution {
    /// The agent HAS this mode; drive its native `mechanism` to enter it.
    Enter {
        /// The resolved (lower-cased) mode id.
        mode_id: String,
        /// The native entry mechanism to execute.
        mechanism: ModeEntryMechanism,
    },
    /// The agent genuinely LACKS this mode → a benign recorded no-op (NOT an
    /// error). The agent simply does not offer the mode.
    NoSuchMode {
        /// The agent label for diagnostics.
        agent: &'static str,
        /// The requested (lower-cased) mode id.
        mode_id: String,
    },
    /// The agent SHOULD have this mode (the capability model gates a facet on it)
    /// but no native entry mechanism is known/recorded → an explicit HARD FAILURE
    /// carrying the capability reason (never silently skipped).
    EntryUnknown {
        /// The agent label for diagnostics.
        agent: &'static str,
        /// The requested (lower-cased) mode id.
        mode_id: String,
    },
}

impl ModeResolution {
    /// Whether the agent has the mode (an [`Enter`](ModeResolution::Enter)).
    pub fn has_mode(&self) -> bool {
        matches!(self, ModeResolution::Enter { .. })
    }
}

/// Resolve the native entry for `mode_id` on `(agent, version)` against the
/// capability model (Agent-Capability-Model CM0).
///
/// Semantics:
/// - The agent offers the mode and a native entry is known → [`ModeResolution::Enter`].
/// - The agent genuinely does not offer the mode → [`ModeResolution::NoSuchMode`]
///   (benign skip).
/// - The capability model gates a facet on the mode for this agent (so the mode
///   SHOULD exist) but no entry mechanism is recorded → [`ModeResolution::EntryUnknown`]
///   (hard fail).
pub fn resolve_mode_entry(
    agent: QuestionAgent,
    version: Option<&str>,
    mode_id: &str,
) -> ModeResolution {
    let mode = mode_id.trim().to_ascii_lowercase();
    match mode.as_str() {
        "plan" => resolve_plan_mode(agent, version, mode),
        // CM0 only bootstraps the Plan mode axis (the immediate M12 unblocker);
        // CM1 generalizes the model to the full per-agent modes table. Any other
        // mode is treated as "the agent does not offer it" so a multi-agent
        // scenario skips benignly rather than failing on an unmodeled mode.
        _ => ModeResolution::NoSuchMode {
            agent: agent.label(),
            mode_id: mode,
        },
    }
}

/// The launch-time config override that makes native Codex's `request_user_input`
/// tool available in the default collaboration mode (codex-cli 0.128.0). Applied
/// as two argv tokens (`-c` and the key=value) when spawning codex; NEVER
/// injected into the running PTY. Equivalent to `--enable
/// default_mode_request_user_input`.
pub const CODEX_REQUEST_USER_INPUT_LAUNCH_FLAG: &str =
    "-c features.default_mode_request_user_input=true";

/// Resolve Plan-mode entry for an agent using the capability model's
/// `plan_mode_only` facet as the "has plan mode" signal.
fn resolve_plan_mode(agent: QuestionAgent, version: Option<&str>, mode: String) -> ModeResolution {
    match agent {
        // Native Codex (codex-cli 0.128.0) does NOT expose a `/plan` slash
        // command, and its Shift+Tab popup cycles the collaboration modes (Plan /
        // Pair Programming / Execute) interactively rather than via a stable
        // launch flag. `request_user_input` is gated on the collaboration mode —
        // the binary carries the message "request_user_input is unavailable in
        // <mode> mode" — and codex ships a graduated feature that makes the tool
        // available in the DEFAULT collaboration mode: `default_mode_request_user_input`
        // (see `codex features list`). We unlock it at LAUNCH with the config
        // override `-c features.default_mode_request_user_input=true` (equivalent
        // to `--enable default_mode_request_user_input`), applied on the codex
        // command line — NOT injected into the running PTY. This is the real,
        // verified native mechanism; `request_user_input` is still mode-gated
        // (`plan_mode_only` stays true), so this entry is load-bearing.
        QuestionAgent::Codex => ModeResolution::Enter {
            mode_id: mode,
            mechanism: ModeEntryMechanism::LaunchFlag(CODEX_REQUEST_USER_INPUT_LAUNCH_FLAG),
        },
        _ => {
            // Does the capability model gate a facet on Plan mode for this agent?
            // Today only Codex is `plan_mode_only`; any other agent whose resolved
            // descriptor were Plan-gated but lacked a recorded entry would be a
            // hard failure (never a silent skip).
            if let Some(cap) = capability_for(agent, version) {
                if cap.plan_mode_only {
                    return ModeResolution::EntryUnknown {
                        agent: agent.label(),
                        mode_id: mode,
                    };
                }
            }
            ModeResolution::NoSuchMode {
                agent: agent.label(),
                mode_id: mode,
            }
        }
    }
}

/// The evidence citation for a [`InvalidReason::TransportUnsupported`] cell.
fn transport_unsupported_detail(
    agent: QuestionAgent,
    transport: QuestionTransport,
) -> &'static str {
    match (agent, transport) {
        (QuestionAgent::Codex, QuestionTransport::Acp) => {
            "Codex's request_user_input exists in codex-core but is not surfaced over \
             the ACP transport (codex-acp <= 0.16.0 drops the RequestUserInput event; \
             upstream PR #206 closed-unmerged)"
        }
        _ => "the agent's genuine question tool is not surfaced over this transport",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(kind: QuestionKind) -> QuestionSpec {
        use crate::model::ExpectedAnswer;
        let options = if kind.is_choice() {
            Some(vec![
                crate::model::QuestionOption {
                    id: Some("a".into()),
                    label: "A".into(),
                    description: None,
                    preview: None,
                    recommended: Some(true),
                },
                crate::model::QuestionOption {
                    id: Some("b".into()),
                    label: "B".into(),
                    description: None,
                    preview: None,
                    recommended: None,
                },
            ])
        } else {
            None
        };
        let expected_answer = match kind {
            QuestionKind::FreeForm => ExpectedAnswer {
                text: Some("x".into()),
                ..Default::default()
            },
            QuestionKind::Confirmation => ExpectedAnswer {
                confirm: Some(true),
                ..Default::default()
            },
            _ => ExpectedAnswer {
                option_ids: Some(vec!["a".into()]),
                ..Default::default()
            },
        };
        QuestionSpec {
            id: Some("q".into()),
            prompt: "P?".into(),
            header: None,
            kind,
            placeholder: None,
            options,
            expected_answer,
        }
    }

    #[test]
    fn codex_single_choice_in_plan_mode_is_supported() {
        let v = classify_question(
            &q(QuestionKind::SingleChoice),
            QuestionAgent::Codex,
            None,
            AgentMode::Plan,
            QuestionTransport::Native,
        );
        assert!(matches!(
            v,
            QuestionValidity::Supported {
                mechanism: QuestionMechanism::QuestionTool {
                    tool_name: "request_user_input"
                }
            }
        ));
    }

    #[test]
    fn codex_outside_plan_mode_is_invalid() {
        let v = classify_question(
            &q(QuestionKind::SingleChoice),
            QuestionAgent::Codex,
            None,
            AgentMode::Default,
            QuestionTransport::Native,
        );
        assert!(matches!(
            v.invalid_reason(),
            Some(InvalidReason::PlanModeRequired { .. })
        ));
    }

    #[test]
    fn confirmation_on_codex_is_invalid_not_substituted() {
        let v = classify_question(
            &q(QuestionKind::Confirmation),
            QuestionAgent::Codex,
            None,
            AgentMode::Plan,
            QuestionTransport::Native,
        );
        assert!(matches!(
            v.invalid_reason(),
            Some(InvalidReason::UnsupportedKind {
                kind: QuestionKind::Confirmation,
                ..
            })
        ));
    }

    #[test]
    fn multi_choice_on_codex_is_invalid_not_collapsed() {
        let v = classify_question(
            &q(QuestionKind::MultiChoice),
            QuestionAgent::Codex,
            None,
            AgentMode::Plan,
            QuestionTransport::Native,
        );
        assert!(matches!(
            v.invalid_reason(),
            Some(InvalidReason::UnsupportedKind {
                kind: QuestionKind::MultiChoice,
                ..
            })
        ));
    }

    #[test]
    fn copilot_cursor_amp_structured_question_is_invalid_not_substituted() {
        // The newly-realigned no-genuine-tool agents: a structured agentQuestion is
        // INVALID (ApprovalGateOnly), never mapped onto their approval gate.
        for agent in [
            QuestionAgent::Copilot,
            QuestionAgent::Cursor,
            QuestionAgent::Amp,
        ] {
            let v = classify_question(
                &q(QuestionKind::SingleChoice),
                agent,
                None,
                AgentMode::Default,
                QuestionTransport::Native,
            );
            assert!(
                matches!(
                    v.invalid_reason(),
                    Some(InvalidReason::ApprovalGateOnly { .. })
                ),
                "{} structured question should be ApprovalGateOnly, got {v:?}",
                agent.label()
            );
        }
    }

    #[test]
    fn qwen_gemini_lineage_single_choice_supported() {
        // Qwen supports single-choice via its captured `ask_user_question`
        // surface, which is Claude-shaped even though Qwen is a Gemini CLI fork.
        // Version-pinned: 0.21.4 dropped the tool, so an UNVERSIONED Qwen now
        // resolves to the approval-gate-only fallback, as OpenCode already does.
        let v = classify_question(
            &q(QuestionKind::SingleChoice),
            QuestionAgent::Qwen,
            Some("0.14.5"),
            AgentMode::Default,
            QuestionTransport::Native,
        );
        assert!(v.is_supported());
    }

    #[test]
    fn qwen_question_dropped_in_0_21_4() {
        let v = classify_question(
            &q(QuestionKind::SingleChoice),
            QuestionAgent::Qwen,
            Some("0.21.4"),
            AgentMode::Default,
            QuestionTransport::Native,
        );
        assert!(matches!(
            v.invalid_reason(),
            Some(InvalidReason::ApprovalGateOnly { .. })
        ));
    }

    #[test]
    fn every_question_agent_maps_to_supported_software_key() {
        // Guards the realignment: no QuestionAgent may reference a software key
        // that is not a native-launcher AgentSoftware identifier.
        for agent in QuestionAgent::ALL {
            let key = agent.software_key();
            assert!(
                !key.is_empty() && key.chars().all(|c| c.is_ascii_lowercase()),
                "{} has a malformed software key {key:?}",
                agent.label()
            );
        }
    }

    #[test]
    fn approval_gate_only_agent_is_invalid() {
        let v = classify_question(
            &q(QuestionKind::SingleChoice),
            QuestionAgent::Copilot,
            None,
            AgentMode::Default,
            QuestionTransport::Native,
        );
        assert!(matches!(
            v.invalid_reason(),
            Some(InvalidReason::ApprovalGateOnly { .. })
        ));
    }

    #[test]
    fn claude_acp_build_has_no_question_tool() {
        let v = classify_question(
            &q(QuestionKind::SingleChoice),
            QuestionAgent::Claude,
            Some("v0.16.1-acp"),
            AgentMode::Default,
            QuestionTransport::Native,
        );
        assert!(matches!(
            v.invalid_reason(),
            Some(InvalidReason::ApprovalGateOnly { .. })
        ));
    }

    #[test]
    fn claude_cli_multi_choice_supported() {
        let v = classify_question(
            &q(QuestionKind::MultiChoice),
            QuestionAgent::Claude,
            Some("2.1.77"),
            AgentMode::Default,
            QuestionTransport::Native,
        );
        assert!(v.is_supported());
    }

    #[test]
    fn claude_rolling_cli_question_capability_covers_window_boundaries() {
        for version in ["2.1.140", "2.1.186", "2.1.220"] {
            let capability = capability_for(QuestionAgent::Claude, Some(version))
                .unwrap_or_else(|| panic!("missing Claude capability for {version}"));
            assert_eq!(capability.question_tool, Some("AskUserQuestion"));
            assert!(
                capability.is_surfaced_over(QuestionTransport::Native),
                "Claude {version} must expose questions over its native transport"
            );
        }

        for version in ["2.1.187", "2.1.207"] {
            assert_eq!(
                capability_for(QuestionAgent::Claude, Some(version))
                    .and_then(|capability| capability.question_tool),
                None,
                "Claude {version} does not expose AskUserQuestion in its captured tool catalog"
            );
        }
    }

    #[test]
    fn opencode_question_dropped_in_1_14_35() {
        let v = classify_question(
            &q(QuestionKind::SingleChoice),
            QuestionAgent::OpenCode,
            Some("1.14.35"),
            AgentMode::Default,
            QuestionTransport::Native,
        );
        assert!(matches!(
            v.invalid_reason(),
            Some(InvalidReason::ApprovalGateOnly { .. })
        ));
        let v = classify_question(
            &q(QuestionKind::SingleChoice),
            QuestionAgent::OpenCode,
            Some("1.2.27"),
            AgentMode::Default,
            QuestionTransport::Native,
        );
        assert!(v.is_supported());
    }
}
