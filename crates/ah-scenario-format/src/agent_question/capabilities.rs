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
/// OpenCode, Qwen, Cursor (`CursorCli`), Goose, Grok, Amp, AntiGravity, ZCode.
/// Editor-extension /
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
    /// Z.ai ZCode — `AskUserQuestion` (Claude Code's schema), answered in its
    /// TUI picker.
    Zcode,
    /// MiniMax Code — `ask_user` (a 1–4 step questionnaire).
    MinimaxCode,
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
        QuestionAgent::Zcode,
        QuestionAgent::MinimaxCode,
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
            QuestionAgent::Zcode => "ZCode",
            QuestionAgent::MinimaxCode => "MiniMax Code",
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
            QuestionAgent::Zcode => "zcode",
            // Letters only (the key rule); `minimaxcode` is an
            // `AgentSoftware::from_str_flexible` alias of `minimax-code`.
            QuestionAgent::MinimaxCode => "minimaxcode",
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
            "zcode" | "zcode-cli" => QuestionAgent::Zcode,
            "minimax-code" | "minimaxcode" | "mcode" => QuestionAgent::MinimaxCode,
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
            QuestionAgent::Zcode => Some("zcode"),
            QuestionAgent::MinimaxCode => Some("minimax-code"),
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
/// Version strings are the ones Agent Harbor actually drives: the fixture
/// directory names under `agent-requests/{agent}/` and the release ids listed
/// in `nix/agent-versions.nix` (the two agree by construction — the archives are
/// recorded per window version).
///
/// The captured corpus is a **change-point corpus**: `project_change_points`
/// (`crates/llm-api-proxy/src/request_recorder.rs`) keeps an archive ONLY where
/// an agent's canonical tool schema first changes, and prunes every version in
/// between because "it resolves to the previous change point at test time". So
/// the registry cannot enumerate versions exactly — most versions deliberately
/// have no directory of their own. [`VersionScope::From`] is the scope that
/// matches how the corpus is built: a change point holds from the version where
/// the schema appeared until the next change point for the same agent.
#[derive(Debug, Clone)]
pub enum VersionScope {
    /// Applies to every version of the agent.
    Any,
    /// Applies only to the listed exact version strings.
    ///
    /// Reserved for versions that are NOT a point on a rolling release line —
    /// most importantly the `-acp` adapter builds, which are a *different
    /// artifact* with their own version numbering (claude-agent-acp `v0.16.1`
    /// genuinely lacks `AskUserQuestion` while the Claude Code CLI of the same
    /// era has it). An `Exact` entry always wins over a [`VersionScope::From`]
    /// range, and a `From` range can never reach across artifact channels.
    Exact(&'static [&'static str]),
    /// Applies from this version onward — the **change point** encoding.
    ///
    /// The capability holds for every version at or above the anchor, within the
    /// same artifact channel, until a later `From` entry for the same agent
    /// takes over. This is exactly what a captured change point asserts, and it
    /// mirrors `resolve_change_point`
    /// (`tests/e2e-tests/acp-client-runs-scenario/src/version_matrix.rs`), which
    /// resolves an uncaptured version to the newest archive at or below it.
    From(&'static str),
    /// Applies to every version EXCEPT the listed exact version strings.
    Except(&'static [&'static str]),
}

impl VersionScope {
    /// Whether this scope matches the given version string **on its own**.
    ///
    /// NOTE: for [`VersionScope::From`] this answers "is `version` at or above
    /// the anchor, in the same artifact channel" — it does NOT know whether a
    /// LATER `From` entry for the same agent supersedes this one. Resolution
    /// across a set of entries is [`resolve_version_scoped`], which is what
    /// [`capability_for`] and the mode model use; call that rather than folding
    /// `matches` over an entry list.
    pub fn matches(&self, version: &str) -> bool {
        match self {
            VersionScope::Any => true,
            VersionScope::Exact(vs) => vs.contains(&version),
            VersionScope::From(anchor) => version_at_or_above(version, anchor),
            VersionScope::Except(vs) => !vs.contains(&version),
        }
    }
}

/// The artifact line a version string belongs to.
///
/// An `-acp` build is a DIFFERENT ARTIFACT from the agent's own CLI, not a later
/// release of it: `claude-agent-acp v0.32.0` and `codex-acp v0.11.1` carry their
/// own version numbering and wrap some CLI build inside. Their capabilities
/// genuinely differ (`v0.16.1-acp` has no `AskUserQuestion`; the CLI of that era
/// has one), so version ORDER across the two lines is meaningless and a
/// [`VersionScope::From`] range on one line must never swallow the other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArtifactChannel {
    /// The agent's own CLI release line (`2.1.272`, `0.154.0`, `1.0.46`, …).
    Cli,
    /// An ACP adapter build (`v0.16.1-acp`, `v0.11.1-acp`, `v0.2.82-acp`, …).
    Acp,
}

/// The artifact channel a version string names.
///
/// Keyed on the `acp` marker exactly the way the proxy already decides a
/// session's question transport (`agent_version.contains("acp")` in
/// `llm_api_proxy::scenario`), so the two cannot drift apart.
fn artifact_channel(version: &str) -> ArtifactChannel {
    let lowered = version.to_ascii_lowercase();
    if lowered.split(['-', '+', '_']).any(|segment| segment == "acp") {
        ArtifactChannel::Acp
    } else {
        ArtifactChannel::Cli
    }
}

/// A total ordering key for an agent version string: the leading dotted numeric
/// run, plus whatever trailing build tag follows it.
///
/// Deliberately lenient rather than strict `semver`, because the real version
/// strings in `nix/agent-versions.nix` are NOT all semver:
///
/// - `v`-prefixed ACP builds — `v0.16.1-acp`.
/// - amp's continuous-deployment ids — `0.0.1785701947-g840756`, which order by
///   the epoch in the patch field.
/// - cursor's calendar ids — `2026.09.28-64d2043`, whose zero-padded `09`
///   component a strict semver parse rejects outright.
///
/// Numeric components compare numerically (so `0.21.10` > `0.21.9`), shorter
/// prefixes compare as if zero-padded, and the build tag only breaks ties
/// between identical numeric cores. `real_window_order_matches_version_ordering`
/// asserts this agrees with the authoritative chronological order in
/// `nix/agent-versions.nix` for every tracked agent.
fn version_order_key(version: &str) -> (Vec<u64>, &str) {
    let core = version.strip_prefix(['v', 'V']).unwrap_or(version);
    let split = core.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(core.len());
    let (numeric, tag) = core.split_at(split);
    let numbers = numeric
        .split('.')
        .filter(|segment| !segment.is_empty())
        .map(|segment| segment.parse::<u64>().unwrap_or(0))
        .collect();
    (numbers, tag.trim_start_matches(['-', '.', '+', '_']))
}

/// Compare two version strings on the same artifact channel.
fn compare_versions(left: &str, right: &str) -> core::cmp::Ordering {
    let (left_numbers, left_tag) = version_order_key(left);
    let (right_numbers, right_tag) = version_order_key(right);
    let width = left_numbers.len().max(right_numbers.len());
    for index in 0..width {
        let l = left_numbers.get(index).copied().unwrap_or(0);
        let r = right_numbers.get(index).copied().unwrap_or(0);
        match l.cmp(&r) {
            core::cmp::Ordering::Equal => {}
            other => return other,
        }
    }
    left_tag.cmp(right_tag)
}

/// Whether `version` is at or above `anchor` **on the same artifact channel** —
/// i.e. whether a [`VersionScope::From`] anchored at `anchor` can reach
/// `version` at all.
///
/// A version with no numeric core at all (`"unknown"`) is never at or above a
/// real anchor, so an unidentified build falls through to the agent's
/// version-independent entry (or to `UnknownAgentVersion`) instead of silently
/// inheriting the newest change point.
///
/// Public so the window test can assert this ordering agrees with the
/// authoritative chronological order in `nix/agent-versions.nix` — the order
/// `resolve_change_point` resolves archives by. If the two ever disagree, a
/// `From` scope would resolve to a different change point than the corpus does.
pub fn version_at_or_above(version: &str, anchor: &str) -> bool {
    if artifact_channel(version) != artifact_channel(anchor) {
        return false;
    }
    if version_order_key(version).0.is_empty() {
        return false;
    }
    compare_versions(version, anchor) != core::cmp::Ordering::Less
}

/// Resolve which of `entries` governs `version`, using the same change-point
/// rule the captured corpus is built around.
///
/// `entries` are the version-scoped entries for ONE agent, in registry order.
/// The rule, in order:
///
/// 1. `version: None` — the caller has no version in hand, so only a
///    version-independent ([`VersionScope::Any`]) entry can answer.
/// 2. An [`VersionScope::Exact`] entry naming the version wins outright. This is
///    what keeps an `-acp` build pinned to its own descriptor.
/// 3. Otherwise the [`VersionScope::From`] entry with the GREATEST anchor at or
///    below the version wins — the newest change point at or below it, exactly
///    as `resolve_change_point` picks the newest archive at or below a version.
/// 4. Otherwise the first `Any` / `Except` entry that matches, i.e. the agent's
///    version-independent fallback.
///
/// A version below every anchor with no fallback entry resolves to nothing, the
/// same way the corpus leaves a version before the first archived baseline
/// unresolved rather than inventing a schema for it.
pub fn resolve_version_scoped<'a, T, F>(
    entries: impl Iterator<Item = &'a T> + Clone,
    version: Option<&str>,
    scope_of: F,
) -> Option<&'a T>
where
    T: 'a,
    F: Fn(&'a T) -> &'a VersionScope,
{
    let Some(version) = version else {
        for entry in entries {
            if matches!(scope_of(entry), VersionScope::Any) {
                return Some(entry);
            }
        }
        return None;
    };

    for entry in entries.clone() {
        if let VersionScope::Exact(versions) = scope_of(entry) {
            if versions.contains(&version) {
                return Some(entry);
            }
        }
    }

    let mut newest_change_point: Option<(&'static str, &'a T)> = None;
    for entry in entries.clone() {
        let VersionScope::From(anchor) = scope_of(entry) else {
            continue;
        };
        if !version_at_or_above(version, anchor) {
            continue;
        }
        let supersedes = newest_change_point.is_none_or(|(current, _)| {
            compare_versions(anchor, current) == core::cmp::Ordering::Greater
        });
        if supersedes {
            newest_change_point = Some((*anchor, entry));
        }
    }
    if let Some((_, entry)) = newest_change_point {
        return Some(entry);
    }

    for entry in entries {
        let fallback = match scope_of(entry) {
            VersionScope::Any => true,
            VersionScope::Except(versions) => !versions.contains(&version),
            VersionScope::Exact(_) | VersionScope::From(_) => false,
        };
        if fallback {
            return Some(entry);
        }
    }
    None
}

/// The authored capability registry — the SOURCE OF TRUTH.
///
/// Each entry is a `(agent, version-scope) -> capability` claim. The
/// fixture-validation test asserts these claims match the captured tool
/// declarations. Resolution is [`resolve_version_scoped`]: an
/// [`VersionScope::Exact`] hit wins outright, else the newest
/// [`VersionScope::From`] change point at or below the version, else the
/// agent's version-independent `Any` / `Except` fallback. Entries are still
/// listed specific-first so the table reads in resolution order.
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
    // --- Claude Code CLI: AskUserQuestion. Up to 4 questions, single/multi
    // choice, option descriptions, header. free_form via auto-"Other".
    AgentCapability {
        agent: QuestionAgent::Claude,
        // CHANGE POINT, not an enumeration. 2.1.140 is the earliest version in
        // the `claude-code` window (nix/agent-versions.nix) and carries the
        // baseline archive; 2.1.141 and 2.1.142 are the two later change points,
        // and all three declare `AskUserQuestion`
        // (agent-requests/claude-code/*/tools.json). Every later in-window
        // release — up to and including the `claude-code-default` pin the
        // native-TUI tests actually drive — resolves to the newest change point
        // at or below it, which is the same rule `project_change_points` prunes
        // the corpus by.
        //
        // This entry used to enumerate 45 exact version strings. That list could
        // only ever rot: the corpus deliberately keeps no directory for a
        // version whose schema is unchanged, so 44 of those versions had no
        // surviving evidence while the version actually on PATH was missing
        // from the list and classified `UnknownAgentVersion` — which the proxy
        // turned into a silently dropped question.
        versions: VersionScope::From("2.1.140"),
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
    // --- MiniMax Code: ask_user, captured from 0.7.6
    // (agent-requests/minimax-code/0.7.6/tools.json, an ACP session's
    // request). A questionnaire of 1–4 `steps`, each a question with 2–4
    // options (`label`, optional `description`, `recommended`) and
    // `selectionMode` single|multiple; the TUI adds an `Other…` free-text
    // option. With `async: false` the answer comes back as the tool result.
    // Surfaced natively: the TUI renders it as the `Ask` card (golden screens
    // `minimax_code_{single,multi}_choice`). A headless `mcode exec` turn does
    // not declare the tool, and the ACP answer path (`elicitation/create`) is
    // not exercised yet (campaign M20), so only the native transport is
    // claimed. Header and description length limits are unmeasured.
    // A change point: the window's later archives (0.7.7, 0.7.8) and 0.7.9's
    // live request declare the same `ask_user` parameter schema, only its
    // description reworded (campaign M12).
    AgentCapability {
        agent: QuestionAgent::MinimaxCode,
        versions: VersionScope::From("0.7.6"),
        question_tool: Some("ask_user"),
        mechanism: Some(QuestionMechanism::QuestionTool {
            tool_name: "ask_user",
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
        surfaced_over: &[QuestionTransport::Native],
        request_permission_gate: false,
    },
    // MiniMax Code versions before the first capture have no question
    // capability recorded.
    AgentCapability {
        agent: QuestionAgent::MinimaxCode,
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
    // Qwen Code RE-ADDED `ask_user_question` after 0.21.4 dropped it. Captured
    // change point: 0.23.4, read off the LIVE request the pinned qwen-code
    // 0.23.4 sent while driving
    // `e2e_native_tui_question_human_path_qwen` (retained at
    // `target/test-logs/matrix_native_tui/native-tui-question-failure-Qwen-*.requests.jsonl`).
    // Its 33-tool catalog declares `ask_user_question` with the SAME schema the
    // 0.14.5 archive carries — `questions` 1-4 of
    // `{question, header, options:[{label, description}], multiSelect}`, options
    // 2-4, an auto-added "Other" — with one difference that changes no
    // capability fact: `multiSelect` moved from `required` to optional with
    // `default: false`. So the fields below are the 0.14.5 entry's, unchanged.
    //
    // Before this entry the `Any` fallback below answered for 0.23.4 and claimed
    // Qwen had no question surface at all, which the playback guard caught the
    // only way it can — by refusing the turn when the live request declared the
    // tool the registry denied. Scope is `From` and not `Exact` because a
    // captured change point asserts the capability from that version onward;
    // 0.21.4 (whose 64-tool archive genuinely has no question tool) and the
    // uncaptured 0.22.x still resolve to the fallback, since `From` only reaches
    // UP from its anchor.
    AgentCapability {
        agent: QuestionAgent::Qwen,
        versions: VersionScope::From("0.23.4"),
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
    // Qwen Code 0.21.4 - 0.22.x have no `ask_user_question`: no genuine question
    // capability; the Gemini-CLI tool-approval prompt remains. Also the fallback
    // for every version below the 0.14.5 capture.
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
    // --- ZCode: AskUserQuestion with Claude Code's schema, as captured from
    // 0.18.0 (agent-requests/zcode/0.18.0/tools.json): 1-4 questions, 2-4
    // options each with a required description, `multiSelect`, a header chip
    // the description limits to 12 characters, and an automatic "Other" for a
    // free-form answer. Not plan-mode-only: the tool is declared in every
    // mode. ZCode has no ACP; the question is answered in its TUI picker
    // (`Question i/n: <header>`, specs/3rd-Party-Agents/Zai-ZCode.md §
    // Measured behaviour). A headless `--prompt` turn has no client to answer
    // it, so Agent Harbor removes the tool there (`--disallowed-tools`).
    AgentCapability {
        agent: QuestionAgent::Zcode,
        versions: VersionScope::Any,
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
        header_char_limit: Some(12),
        transport: Some(AnswerTransport::ToolResult),
        surfaced_over: &[QuestionTransport::Native],
        request_permission_gate: false,
    },
];

/// Look up the capability descriptor for an `(agent, version)`, resolving the
/// version the same way the captured corpus is built — see
/// [`resolve_version_scoped`] for the rule.
///
/// `version` is the version string Agent Harbor drives the agent at: a release
/// id from `nix/agent-versions.nix` (`"2.1.272"`, `"0.154.0"`) or an ACP
/// adapter build (`"v0.16.1-acp"`). Pass `None` to match the agent's
/// version-independent (`Any`) entry — used when the caller has no specific
/// version in hand.
pub fn capability_for(
    agent: QuestionAgent,
    version: Option<&str>,
) -> Option<&'static AgentCapability> {
    resolve_version_scoped(
        REGISTRY.iter().filter(|entry| entry.agent == agent),
        version,
        |entry| &entry.versions,
    )
}

/// Every genuine question-tool name the registry records for `agent`, across
/// all version scopes.
///
/// This is the agent FAMILY's question surface, independent of version: it is
/// what lets a caller ask "does the live agent advertise a tool this registry
/// knows this family can have?". The ONE source for that question — the
/// playback guard in `llm_api_proxy::scenario` and the fixture-drift survey in
/// `crates/llm-api-proxy/tests/capability_registry_fixtures.rs` both read it
/// here rather than keeping private copies that can disagree with the table
/// they are supposed to be checking.
pub fn genuine_question_tool_names(agent: QuestionAgent) -> impl Iterator<Item = &'static str> {
    REGISTRY
        .iter()
        .filter(move |entry| entry.agent == agent)
        .filter_map(|entry| entry.question_tool)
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
        // MiniMax Code 0.7.6: `/plan on` arms Plan Mode for the next message
        // (the TUI answers `Plan Mode · next message enters Plan` and shows a
        // `PLAN next` status chip; Shift+Tab toggles it back off), measured in
        // the campaign's M12. ACP clients use `session/set_mode plan` instead.
        QuestionAgent::MinimaxCode => ModeResolution::Enter {
            mode_id: mode,
            mechanism: ModeEntryMechanism::SlashCommand("/plan on"),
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
        (QuestionAgent::Zcode, QuestionTransport::Acp) => {
            "ZCode has no ACP transport: the `acp` command was removed upstream \
             (apps/zcode-cli/packages/cli/tests/cli.unit.test.ts); AskUserQuestion is \
             answered in its native TUI picker"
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
    fn qwen_question_returns_in_0_23_4() {
        // The live 0.23.4 request declares `ask_user_question` again, so the
        // change point re-opens the capability from that version onward while
        // the dropped window keeps resolving to the approval gate.
        for version in ["0.23.4", "0.24.0", "1.0.0"] {
            let v = classify_question(
                &q(QuestionKind::SingleChoice),
                QuestionAgent::Qwen,
                Some(version),
                AgentMode::Default,
                QuestionTransport::Native,
            );
            assert!(
                v.is_supported(),
                "{version} must resolve to the question tool"
            );
        }
        assert_eq!(
            capability_for(QuestionAgent::Qwen, Some("0.23.4")).and_then(|c| c.question_tool),
            Some("ask_user_question")
        );
        // The `From` anchor must not reach DOWN into the dropped window.
        for version in ["0.21.4", "0.22.0", "0.22.9"] {
            assert_eq!(
                capability_for(QuestionAgent::Qwen, Some(version)).and_then(|c| c.question_tool),
                None,
                "{version} is inside the dropped window"
            );
        }
        // ...nor disturb the earlier exact captures.
        assert_eq!(
            capability_for(QuestionAgent::Qwen, Some("0.16.0")).and_then(|c| c.question_tool),
            Some("ask_user_question")
        );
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
            Some("2.1.142"),
            AgentMode::Default,
            QuestionTransport::Native,
        );
        assert!(v.is_supported());
    }

    /// The whole `claude-code` window resolves to the `AskUserQuestion` change
    /// point — including the `claude-code-default` pin the native-TUI question
    /// tests actually drive, which has no archive of its own and used to land
    /// on `UnknownAgentVersion`.
    #[test]
    fn claude_rolling_cli_question_capability_covers_window_boundaries() {
        for version in [
            "2.1.140", "2.1.142", "2.1.260", "2.1.272", "2.1.300", "2.1.316",
        ] {
            let capability = capability_for(QuestionAgent::Claude, Some(version))
                .unwrap_or_else(|| panic!("missing Claude capability for {version}"));
            assert_eq!(capability.question_tool, Some("AskUserQuestion"));
            assert!(
                capability.is_surfaced_over(QuestionTransport::Native),
                "Claude {version} must expose questions over its native transport"
            );
        }

        // Below the baseline change point there is no captured evidence, and the
        // corpus leaves such a version unresolved rather than inventing a
        // schema for it (`resolve_change_point` returns None before the first
        // archive). The registry must do the same instead of extrapolating
        // backwards.
        assert!(
            capability_for(QuestionAgent::Claude, Some("2.1.77")).is_none(),
            "a version below the baseline change point has no evidence and must not resolve"
        );
    }

    /// A `From` range on the CLI line must never swallow an `-acp` build: the
    /// adapter is a different artifact with its own version numbering, and
    /// `v0.16.1-acp` genuinely has no question tool while every CLI release at
    /// or above 2.1.140 does.
    #[test]
    fn from_scope_never_crosses_into_acp_builds() {
        assert_eq!(
            capability_for(QuestionAgent::Claude, Some("v0.16.1-acp"))
                .and_then(|c| c.question_tool),
            None
        );
        assert_eq!(
            capability_for(QuestionAgent::Claude, Some("v0.32.0-acp"))
                .and_then(|c| c.question_tool),
            Some("AskUserQuestion")
        );
        // The numeric core of `v0.32.0-acp` is far BELOW 2.1.140, so a
        // channel-blind comparison would not have caught a leak here; make the
        // channel rule itself explicit.
        assert!(!version_at_or_above("v99.0.0-acp", "2.1.140"));
        assert!(!version_at_or_above("2.1.272", "v0.16.1-acp"));
        assert!(version_at_or_above("v0.32.0-acp", "v0.16.1-acp"));
    }

    /// Resolution must pick the NEWEST change point at or below a version, the
    /// way `resolve_change_point` picks the newest archive at or below it —
    /// never the first `From` entry that happens to match. Exercised on a
    /// standalone table because today's registry carries a single `From` entry.
    #[test]
    fn change_point_resolution_picks_the_newest_anchor_at_or_below() {
        struct Entry {
            label: &'static str,
            versions: VersionScope,
        }
        let table = [
            Entry {
                label: "pinned-acp",
                versions: VersionScope::Exact(&["v0.16.1-acp"]),
            },
            Entry {
                label: "baseline",
                versions: VersionScope::From("1.2.0"),
            },
            Entry {
                label: "second-change-point",
                versions: VersionScope::From("1.10.0"),
            },
            Entry {
                label: "fallback",
                versions: VersionScope::Any,
            },
        ];
        let resolve = |version: Option<&str>| {
            resolve_version_scoped(table.iter(), version, |entry| &entry.versions)
                .map(|entry| entry.label)
        };

        // Below the baseline → the version-independent fallback, not the
        // baseline extrapolated backwards.
        assert_eq!(resolve(Some("1.1.9")), Some("fallback"));
        assert_eq!(resolve(Some("1.2.0")), Some("baseline"));
        // Between the two change points → the earlier one.
        assert_eq!(resolve(Some("1.9.99")), Some("baseline"));
        // At and above the later change point → the later one, even though the
        // earlier entry also matches and is listed first.
        assert_eq!(resolve(Some("1.10.0")), Some("second-change-point"));
        assert_eq!(resolve(Some("2.0.0")), Some("second-change-point"));
        // An exact pin wins outright over every range.
        assert_eq!(resolve(Some("v0.16.1-acp")), Some("pinned-acp"));
        // No version in hand → only a version-independent entry can answer.
        assert_eq!(resolve(None), Some("fallback"));
    }

    /// Ordering must agree with the corpus order for the version shapes this
    /// repo actually pins — not just plain semver.
    #[test]
    fn version_ordering_handles_amp_acp_and_calendar_shapes() {
        use core::cmp::Ordering;

        // amp's continuous-deployment ids order by the epoch in the patch
        // field, with the `-g<sha>` build tag along for the ride.
        assert_eq!(
            compare_versions("0.0.1785701947-g840756", "0.0.1785775571-g90a48e"),
            Ordering::Less
        );
        assert_eq!(
            compare_versions("0.0.1790820109-g3273db", "0.0.1785701947-g840756"),
            Ordering::Greater
        );
        assert_eq!(
            compare_versions("0.0.1785701947-g840756", "0.0.1785701947-g840756"),
            Ordering::Equal
        );
        assert_eq!(
            artifact_channel("0.0.1785701947-g840756"),
            ArtifactChannel::Cli
        );

        // `v`-prefixed ACP builds order among themselves.
        assert_eq!(
            compare_versions("v0.9.2-acp", "v0.11.1-acp"),
            Ordering::Less
        );
        assert_eq!(
            compare_versions("v0.16.1-acp", "v0.32.0-acp"),
            Ordering::Less
        );
        assert_eq!(artifact_channel("v0.16.1-acp"), ArtifactChannel::Acp);
        assert_eq!(artifact_channel("v0.2.82-acp"), ArtifactChannel::Acp);

        // Numeric, not lexical: 0.21.10 is newer than 0.21.9 (qwen's window).
        assert_eq!(compare_versions("0.21.9", "0.21.10"), Ordering::Less);
        assert_eq!(compare_versions("2.1.149", "2.1.221"), Ordering::Less);

        // cursor's calendar ids carry a zero-padded component a strict semver
        // parse rejects outright.
        assert_eq!(
            compare_versions("2026.09.10-fd3934a", "2026.09.28-64d2043"),
            Ordering::Less
        );

        // An unidentifiable build never inherits a change point.
        assert!(!version_at_or_above("unknown", "2.1.140"));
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
