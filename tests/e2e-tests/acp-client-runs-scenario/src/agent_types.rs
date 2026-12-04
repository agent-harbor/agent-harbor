// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent type definitions and behavior traits for multi-agent test support.
//!
//! This module provides infrastructure for testing different ACP-compatible agents,
//! each with potentially different behavioral characteristics and spec compliance levels.
//!
//! # Agent Types
//!
//! Currently supported agent types:
//! - **OpenCode**: Production agent with known ACP spec deviations
//! - **MockAgent**: Spec-compliant reference implementation for testing
//!
//! # Agent Behaviors
//!
//! Each agent type has an associated behavior that describes its quirks and deviations:
//! - Cancellation stop reason (spec requires `Cancelled`, OpenCode returns `EndTurn`)
//! - Mode update notifications (spec requires them, OpenCode doesn't emit them)
//! - Permission request timing (spec allows proactive, OpenCode only sends on actual ops)
//!
//! # Usage
//!
//! ```no_run
//! use acp_client_runs_scenario::agent_types::{AgentType, get_agent_behavior};
//!
//! let agent_type = AgentType::OpenCode;
//! let behavior = get_agent_behavior(agent_type);
//!
//! // Check if this agent emits mode updates
//! if behavior.emits_mode_updates() {
//!     // expect CurrentModeUpdate notifications
//! }
//!
//! // Get the expected cancellation stop reason
//! let expected_stop = behavior.expected_cancellation_stop_reason();
//! ```

use agent_client_protocol::StopReason;
use ah_domain_types::AgentSoftware;

/// Declarative capabilities for each agent type
///
/// This struct describes the features and behaviors that an agent type supports,
/// enabling matrix tests to make intelligent decisions about test execution:
/// - Skip scenarios that require unsupported features
/// - Adjust assertion expectations based on capabilities
/// - Select appropriate API styles for agent configuration
///
/// # Example
/// ```no_run
/// use acp_client_runs_scenario::agent_types::AgentType;
///
/// let agent = AgentType::ClaudeCode;
/// let caps = agent.capabilities();
///
/// if caps.supports_thinking {
///     // This agent can handle thinking block scenarios
/// }
///
/// if caps.requires_auth {
///     // Need to authenticate before creating sessions
/// }
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentCapabilities {
    /// Whether agent supports Anthropic thinking blocks
    ///
    /// Thinking blocks are streamed via `SessionUpdate::AgentThoughtChunk`
    /// and represent the agent's internal reasoning before generating responses.
    /// Currently only Claude-based agents support this feature.
    pub supports_thinking: bool,

    /// Whether agent requires authentication before use
    ///
    /// Some agents (like Codex) require explicit authentication via the
    /// `authenticate` method before creating sessions. Others may use
    /// environment variables or config files for credentials.
    pub requires_auth: bool,

    /// Preferred API style (OpenAI or Anthropic)
    ///
    /// This determines how the agent expects to communicate with the LLM backend.
    /// - OpenAI style: Uses Chat Completions API format
    /// - Anthropic style: Uses Messages API format with native thinking support
    pub preferred_api_style: crate::config_gen::ApiStyle,

    /// Whether agent supports multimodal (images, audio, etc.)
    ///
    /// Multimodal agents can handle rich content like images in prompts and
    /// responses. This affects which scenarios can be run with the agent.
    pub supports_multimodal: bool,
}

/// Enumeration of supported agent types for testing
///
/// Each agent type may have different behavioral characteristics and
/// levels of compliance with the ACP specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AgentType {
    /// OpenCode agent with ACP support
    ///
    /// OpenCode is the primary production agent with some known spec deviations:
    /// - Returns `StopReason::EndTurn` instead of `Cancelled` on cancellation
    /// - Does not emit `CurrentModeUpdate` notifications
    /// - Only sends permission requests for actual operations (not proactively)
    #[default]
    OpenCode,

    /// Codex agent with ACP support (from nix-ai-tools)
    ///
    /// OpenAI's Codex CLI agent accessed via the codex-acp wrapper.
    /// Prefers OpenAI-compatible API style.
    Codex,

    /// Claude Code agent with ACP support (from nix-ai-tools)
    ///
    /// Anthropic's Claude Code agent accessed via the claude-agent-acp wrapper.
    /// Prefers Anthropic native API style.
    ClaudeCode,

    /// Goose agent with ACP support (from nix-ai-tools)
    ///
    /// Block's Goose agent with native ACP support via 'goose acp' subcommand.
    /// Prefers OpenAI-compatible API style.
    Goose,

    /// Grok Build CLI agent with ACP support (xAI)
    ///
    /// xAI's Grok Build agent with native ACP support via `grok agent stdio`.
    /// Prefers OpenAI-compatible API style (chat completions + responses APIs).
    /// Requires usable pre-seeded credentials or a Grok API-key env var for non-interactive use.
    Grok,

    /// MiniMax Code CLI agent with ACP support (MiniMax)
    ///
    /// MiniMax's first-party agent with native ACP support via `mcode acp`.
    /// Speaks Anthropic Messages to an `agent-harbor` custom provider the
    /// launcher writes into a synthetic data dir (`MINIMAX_DATA_DIR`), so it
    /// needs no MiniMax account against the mock proxy
    /// (specs/3rd-Party-Agents/MiniMax-Code.md § Measured behaviour).
    MinimaxCode,

    /// Gemini CLI agent (Google)
    ///
    /// Google's Gemini CLI. Renders a genuine structured `ask_user` question in
    /// its native Ink TUI (radio/checkbox). Used by the native-TUI question
    /// automation matrix (RA-Gemini). Prefers an OpenAI-compatible API surface via
    /// the mock proxy.
    Gemini,

    /// Qwen Code CLI agent (Alibaba)
    ///
    /// qwen-code is a fork of Gemini CLI. It renders the SAME genuine structured
    /// `ask_user` question in its native Ink TUI (radio/checkbox), so it shares
    /// Gemini's recognizer. Used by the native-TUI question automation matrix
    /// (RA-Qwen). Unlike Gemini's native `generateContent`, qwen-code speaks an
    /// OpenAI-compatible API surface (reads `OPENAI_BASE_URL`/`OPENAI_API_KEY`),
    /// which is pointed at the mock proxy.
    Qwen,

    /// GitHub Copilot CLI (github-copilot-cli 1.0.40)
    ///
    /// GitHub's Copilot CLI, driven through its NATIVE interactive TUI here
    /// (RA-Copilot). Copilot is an **ApprovalPromptOnly** agent (Agent-Question-
    /// Automation M13): it has NO structured agent-initiated question tool. Its
    /// genuine native consent surface is the on-screen TOOL-EXECUTION approval
    /// prompt it renders before running a gated tool (e.g. `bash`), recognized by
    /// `recognize_approval_prompt` (the numbered `1. Yes` / `[y/N]` heuristic).
    ///
    /// Copilot uses BYOK against the mock proxy (`COPILOT_PROVIDER_BASE_URL` ending
    /// in `/v1`, `COPILOT_PROVIDER_API_KEY`, `COPILOT_MODEL`, `COPILOT_PROVIDER_WIRE_API=completions`,
    /// `COPILOT_OFFLINE=true`) — NO GitHub auth. It speaks an OpenAI-compatible
    /// Chat Completions surface (streaming SSE + tool calls).
    Copilot,

    /// Amp CLI agent (Sourcegraph)
    ///
    /// Amp is driven through its NATIVE interactive TUI here (RA-Amp). Amp is an
    /// **ApprovalPromptOnly** agent: it has NO structured agent-initiated question
    /// tool. Its genuine native consent surface is the on-screen native
    /// "Approval Required" dialog it renders before running a gated tool (e.g.
    /// `Bash`), recognized by `recognize_amp_approval` (the boxed dialog with the
    /// `‣` focus marker and the fixed `Allow Once` / `Reject with feedback` /
    /// `Allow All …` labels).
    ///
    /// Unlike the other agents, Amp does NOT speak an OpenAI/Anthropic HTTP
    /// surface to the mock proxy. It speaks Sourcegraph's RivetKit / thread-actor
    /// protocol via `AMP_URL`, which the `llm-api-proxy` amp backend
    /// (`amp_poc_backend::amp_proto`, mounted under `/api/*` + `/actors/*`)
    /// serves. The proxy leases a `Bash: touch <marker>` tool over that protocol
    /// so real amp renders the approval dialog for the recorder pipe to answer.
    Amp,

    /// Cursor CLI agent (cursor-agent), driven through its NATIVE interactive Ink
    /// TUI here (RA-Cursor).
    ///
    /// Cursor is an **ApprovalPromptOnly** agent: like Amp, it has NO structured
    /// agent-initiated question tool. Its genuine native consent surface is the
    /// on-screen Ink "Run this command?" approval dialog it renders before running
    /// a gated shell command, recognized by `recognize_cursor_approval` (the boxed
    /// dialog whose focused option is `Run (once)`).
    ///
    /// Unlike the other OpenAI-HTTP agents, cursor talks to its backend via
    /// Cursor's Connect/protobuf `agent.v1.AgentService/RunSSE` +
    /// `aiserver.v1.BidiService/BidiAppend` wire, which the `llm-api-proxy`
    /// `cursor_proto` mock serves. cursor reaches that mock via the
    /// CONNECT-REDIRECT MITM (NOT a base-URL override); the mock leases a shell
    /// tool with `skip_approval:false` so real cursor renders its approval dialog
    /// for the recorder pipe to answer `Run (once)`.
    Cursor,

    /// Mock agent for spec-compliant reference testing
    ///
    /// This is a hypothetical spec-compliant agent for testing the test infrastructure
    /// itself. It follows all ACP spec requirements exactly.
    MockAgent,

    /// AntiGravity agent
    AntiGravity,

    /// Z.ai ZCode (`zcode`), driven only through its native TUI: ZCode has no
    /// ACP (the `acp` command was removed upstream). Its provider is routed to
    /// the scenario proxy through the launch home's `provider_config.json`
    /// (Anthropic Messages).
    Zcode,
}

impl From<AgentSoftware> for AgentType {
    /// Convert from the canonical AgentSoftware type to the test-specific AgentType.
    ///
    /// Note: AgentSoftware variants that don't have test implementations (like Copilot,
    /// CursorCli, Acp, and cloud agents) will map to OpenCode as a
    /// fallback since we don't have specific test implementations for them yet.
    fn from(software: AgentSoftware) -> Self {
        match software {
            AgentSoftware::Opencode => AgentType::OpenCode,
            AgentSoftware::Codex => AgentType::Codex,
            AgentSoftware::Claude => AgentType::ClaudeCode,
            AgentSoftware::Goose => AgentType::Goose,
            AgentSoftware::Grok => AgentType::Grok,
            AgentSoftware::Gemini => AgentType::Gemini,
            AgentSoftware::Qwen => AgentType::Qwen,
            AgentSoftware::Copilot => AgentType::Copilot,
            AgentSoftware::Amp => AgentType::Amp,
            AgentSoftware::AntiGravity => AgentType::AntiGravity,
            AgentSoftware::Zcode => AgentType::Zcode,
            // Cloud agents map to their local equivalents for testing purposes
            AgentSoftware::CloudCodex => AgentType::Codex,
            AgentSoftware::CloudCopilot => AgentType::Copilot,
            AgentSoftware::CloudCursor => AgentType::OpenCode,
            AgentSoftware::CloudJules => AgentType::OpenCode,
            AgentSoftware::CursorCli | AgentSoftware::Cursor => AgentType::Cursor,
            // Agents without specific test implementations fallback to OpenCode
            // (Muse joins the matrix with its own test type in its campaign's
            // M14.)
            AgentSoftware::Acp | AgentSoftware::Antigravity | AgentSoftware::Muse => {
                AgentType::OpenCode
            }
            AgentSoftware::MinimaxCode => AgentType::MinimaxCode,
        }
    }
}

impl TryFrom<AgentType> for AgentSoftware {
    type Error = &'static str;

    /// Try to convert from the test-specific AgentType to the canonical AgentSoftware.
    ///
    /// Note: MockAgent doesn't have a corresponding AgentSoftware variant since it's
    /// a test-only implementation.
    fn try_from(agent: AgentType) -> Result<Self, Self::Error> {
        match agent {
            AgentType::OpenCode => Ok(AgentSoftware::Opencode),
            AgentType::Codex => Ok(AgentSoftware::Codex),
            AgentType::ClaudeCode => Ok(AgentSoftware::Claude),
            AgentType::Goose => Ok(AgentSoftware::Goose),
            AgentType::Grok => Ok(AgentSoftware::Grok),
            AgentType::MinimaxCode => Ok(AgentSoftware::MinimaxCode),
            AgentType::Gemini => Ok(AgentSoftware::Gemini),
            AgentType::Qwen => Ok(AgentSoftware::Qwen),
            AgentType::Copilot => Ok(AgentSoftware::Copilot),
            AgentType::Amp => Ok(AgentSoftware::Amp),
            AgentType::Cursor => Ok(AgentSoftware::CursorCli),
            AgentType::AntiGravity => Ok(AgentSoftware::AntiGravity),
            AgentType::Zcode => Ok(AgentSoftware::Zcode),
            AgentType::MockAgent => {
                Err("MockAgent is test-only and has no AgentSoftware equivalent")
            }
        }
    }
}

impl AgentType {
    /// Map this test agent type to the capability-registry agent + the
    /// fixture-version key that describes the ACP build the matrix actually
    /// drives (Agent-Question-Automation M9). `None` for agents the registry does
    /// not describe (MockAgent).
    ///
    /// The version key selects the ACP-build capability descriptor:
    /// - **ClaudeCode** → `v0.16.1-acp` (the ACP build OMITS `AskUserQuestion`, so
    ///   its only consent mechanism is the `request_permission` approval gate).
    /// - **Codex** → an `-acp` capture where `request_user_input` exists but is
    ///   Plan-mode-only (the matrix drives default mode, not Plan).
    /// - **OpenCode** → the current build, where `question` was dropped.
    pub fn registry_agent(
        &self,
    ) -> Option<(
        ah_scenario_format::agent_question::QuestionAgent,
        &'static str,
    )> {
        use ah_scenario_format::agent_question::QuestionAgent;
        match self {
            AgentType::ClaudeCode => Some((QuestionAgent::Claude, "v0.16.1-acp")),
            AgentType::Codex => Some((QuestionAgent::Codex, "v0.11.1-acp")),
            AgentType::OpenCode => Some((QuestionAgent::OpenCode, "1.14.35")),
            AgentType::Goose => Some((QuestionAgent::Goose, "unknown")),
            AgentType::Grok => Some((QuestionAgent::Grok, "unknown")),
            // MiniMax Code 0.7.6 declares `ask_user`, surfaced natively only:
            // the ACP answer path is unmeasured (campaign M20), so an ACP cell
            // classifies as transport-unsupported rather than being scripted.
            AgentType::MinimaxCode => Some((QuestionAgent::MinimaxCode, "0.7.6")),
            // Gemini's `ask_user` capability is version-independent (VersionScope::Any);
            // the concrete native version is threaded to the proxy separately.
            AgentType::Gemini => Some((QuestionAgent::Gemini, "0.40.1")),
            // Qwen Code (Gemini-CLI fork) shares Gemini's version-independent
            // `ask_user` capability; the native version is threaded to the proxy
            // separately.
            AgentType::Qwen => Some((QuestionAgent::Qwen, "0.14.5")),
            // Copilot is ApprovalPromptOnly: it has no structured question tool,
            // so its consent is the on-screen tool-approval gate. Version-pinned to
            // the tested github-copilot-cli build.
            AgentType::Copilot => Some((QuestionAgent::Copilot, "1.0.40")),
            // Amp is ApprovalPromptOnly: it has no structured question tool, so its
            // consent is the on-screen native "Approval Required" dialog. Version-
            // pinned to the tested amp-cli build.
            AgentType::Amp => Some((QuestionAgent::Amp, "0.0.1782120930")),
            // Cursor is ApprovalPromptOnly: no structured question tool, so its
            // consent is the on-screen Ink "Run this command?" dialog. Version-
            // pinned to the tested cursor-cli build (2026.06.19 is the first build
            // that reliably completes the native-TUI approval round-trip; older
            // builds stall the render / drop the answer keystroke).
            AgentType::Cursor => Some((QuestionAgent::Cursor, "2026.06.19")),
            AgentType::AntiGravity => Some((QuestionAgent::AntiGravity, "1.0.0")),
            AgentType::Zcode => Some((QuestionAgent::Zcode, "0.18.0")),
            AgentType::MockAgent => None,
        }
    }

    /// Classify a scenario `agentQuestion` against this agent's ACP-build
    /// capability via the M9/M11 validity gate. The matrix drives agents in their
    /// default (non-Plan) mode over an ACP adapter, so `AgentMode::Default` and
    /// `QuestionTransport::Acp` are used — a tool that exists in core but is not
    /// surfaced over ACP is INVALID (`TransportUnsupported`).
    ///
    /// Returns `None` for agents the registry does not describe.
    pub fn classify_agent_question(
        &self,
        event: &ah_scenario_format::AgentQuestionData,
    ) -> Option<ah_scenario_format::agent_question::QuestionValidity> {
        use ah_scenario_format::agent_question::{AgentMode, QuestionTransport, classify};
        let (agent, version) = self.registry_agent()?;
        // The matrix drives these agents over an ACP adapter, so classify with
        // the ACP transport: a tool that exists in core but is not surfaced over
        // ACP (e.g. Codex request_user_input via codex-acp <= 0.16.0) is INVALID.
        Some(classify(
            event,
            agent,
            Some(version),
            AgentMode::Default,
            QuestionTransport::Acp,
        ))
    }

    /// Get the preferred binary name for this agent type
    ///
    /// # Returns
    /// The name of the executable to spawn for this agent type
    ///
    /// # Notes
    ///
    /// - **Goose**: Prefers the `goose-local` wrapper. Both it and the bare
    ///   `goose` now resolve to `goose-versions.${agentVersions.goose-default}`
    ///   (nix/package-sets/tools.nix), so the preference order no longer picks
    ///   between two different builds — it only keeps the matrix off a
    ///   system-installed `goose`. See `GooseBehavior` for the historical ACP
    ///   stdio bug that made the wrapper necessary in the first place.
    pub fn binary_name(&self) -> &'static str {
        self.binary_names()
            .iter()
            .copied()
            .find(|binary| which::which(binary).is_ok())
            .unwrap_or(self.binary_names()[0])
    }

    /// Get accepted executable names for this agent type, in preference order.
    ///
    /// Claude Code's nix package is still named `claude-code-acp`, but current
    /// builds install the executable as `claude-agent-acp`. Keeping the old
    /// executable as an alias preserves compatibility with older environments
    /// while making the matrix use the currently installed wrapper.
    pub fn binary_names(&self) -> &'static [&'static str] {
        match self {
            AgentType::OpenCode => &["opencode-local"],
            AgentType::Codex => &["codex-acp"],
            AgentType::ClaudeCode => &["claude-agent-acp", "claude-code-acp"],
            // Prefer the goose-local wrapper so a system-installed `goose` cannot
            // shadow the pinned build; both resolve to goose-default in the flake.
            AgentType::Goose => &["goose-local", "goose"],
            AgentType::Grok => &["grok"],
            AgentType::MinimaxCode => &["mcode"],
            AgentType::Gemini => &["gemini"],
            AgentType::Qwen => &["qwen"],
            AgentType::Copilot => &["copilot"],
            AgentType::Amp => &["amp"],
            AgentType::Cursor => &["cursor-agent"],
            AgentType::MockAgent => &["mock-agent"],
            AgentType::AntiGravity => &["agy"],
            AgentType::Zcode => &["zcode"],
        }
    }

    /// Resolve this agent's executable from the available binary aliases.
    pub fn resolve_binary(&self) -> Option<std::path::PathBuf> {
        self.binary_names().iter().find_map(|binary| which::which(binary).ok())
    }

    /// The NATIVE interactive CLI binary for this agent (as opposed to the ACP
    /// wrapper in `binary_names`) — the one the native-TUI recorder path actually
    /// launches, used to detect the agent version reported to the mock proxy.
    /// `None` for agents without a native interactive binary (MockAgent).
    pub fn native_tui_binary(&self) -> Option<&'static str> {
        match self {
            AgentType::ClaudeCode => Some("claude"),
            AgentType::Codex => Some("codex"),
            AgentType::Goose => Some("goose"),
            AgentType::Grok => Some("grok"),
            AgentType::MinimaxCode => Some("mcode"),
            AgentType::OpenCode => Some("opencode"),
            AgentType::Gemini => Some("gemini"),
            AgentType::Qwen => Some("qwen"),
            AgentType::Copilot => Some("copilot"),
            AgentType::Amp => Some("amp"),
            AgentType::Cursor => Some("cursor-agent"),
            AgentType::AntiGravity => Some("agy"),
            AgentType::Zcode => Some("zcode"),
            AgentType::MockAgent => None,
        }
    }

    /// Get the ACP-specific command line arguments for this agent type
    ///
    /// # Returns
    /// Vector of arguments to pass when spawning the agent in ACP mode
    ///
    /// # Note on MockAgent
    /// MockAgent requires a scenario path which must be passed separately via
    /// `scenario_args()`. The `acp_args()` returns an empty vector for MockAgent
    /// because there's no "acp" subcommand - it runs in ACP mode by default.
    pub fn acp_args(&self) -> Vec<&'static str> {
        match self {
            AgentType::OpenCode => vec!["acp"],
            AgentType::Codex => vec![], // codex-acp binary launches directly in ACP mode
            AgentType::ClaudeCode => vec![], // claude-agent-acp binary launches directly in ACP mode
            AgentType::Goose => vec!["acp"],
            AgentType::Grok => vec!["agent", "stdio"],
            AgentType::MinimaxCode => vec!["acp"],
            // Gemini is driven only through its NATIVE TUI here (RA-Gemini); no ACP
            // subcommand is used.
            AgentType::Gemini => vec![],
            // Qwen (Gemini-CLI fork) is likewise driven only through its NATIVE TUI
            // here (RA-Qwen); no ACP subcommand is used.
            AgentType::Qwen => vec![],
            // Copilot is driven only through its NATIVE TUI here (RA-Copilot); no
            // ACP subcommand is used (copilot has an `--acp` mode but the consent
            // round-trip exercises the native approval surface).
            AgentType::Copilot => vec![],
            // Amp is driven only through its NATIVE TUI here (RA-Amp); no ACP
            // subcommand is used.
            AgentType::Amp => vec![],
            // Cursor is driven only through its NATIVE TUI here (RA-Cursor); no ACP
            // subcommand is used.
            AgentType::Cursor => vec![],
            AgentType::MockAgent => vec![], // mock-agent runs in ACP mode by default, needs --scenario
            // AntiGravity is driven only through its NATIVE TUI / headless
            // --print path; `agy` exposes no ACP subcommand at all.
            AgentType::AntiGravity => vec![],
            // ZCode has no ACP; it is driven only through its native TUI.
            AgentType::Zcode => vec![],
        }
    }

    /// Check if this agent type requires a scenario path argument
    ///
    /// MockAgent requires a scenario file to replay, while production agents
    /// use the LLM API Proxy which injects scenarios via the LLM API.
    ///
    /// # Returns
    /// `true` if the agent needs a scenario path passed via command line
    pub fn requires_scenario_arg(&self) -> bool {
        matches!(self, AgentType::MockAgent)
    }

    /// Check if this agent type requires the LLM API Proxy
    ///
    /// Production agents need the proxy to mock LLM responses, while MockAgent
    /// replays scenarios directly without needing the proxy.
    ///
    /// # Returns
    /// `true` if the agent needs the LLM API Proxy running
    pub fn requires_proxy(&self) -> bool {
        !matches!(self, AgentType::MockAgent)
    }

    /// Detect the agent version from the installed binary's nix store path.
    ///
    /// Parses the version from paths like `/nix/store/...-codex-acp-0.10.0/bin/codex-acp`.
    /// Returns `None` if the binary is not found or the version cannot be extracted.
    pub fn detect_agent_version(&self) -> Option<String> {
        let binary = self.resolve_binary()?;
        let path_str = binary.to_str()?;
        if let Some(version) = parse_nix_store_version(path_str, self.version_path_markers()) {
            return Some(format!("v{}-acp", version));
        }
        // Fall back to peeking into wrapped bash scripts. Our nix overlay
        // re-wraps `claude-agent-acp` with an explicit
        // `CLAUDE_CODE_EXECUTABLE=...` exec line, and earlier iterations
        // produced wrappers whose store path looked like
        // `claude-agent-acp-fixed/bin/claude-agent-acp`. The naive nix-store
        // parser then read "fixed" as the version, and the LLM API proxy's
        // scenario engine couldn't match a real response set — every
        // matrix-test claude prompt would block for 120s. Read the wrapper
        // and recover the underlying `<pname>-<version>` store path so
        // version detection survives any re-wrap.
        //
        // Search the full file with each marker in turn (not line-by-line
        // with the full marker list): a Claude wrapper holds both
        // `claude-code-2.1.137` (the CLAUDE_CODE_EXECUTABLE env line) and
        // `claude-agent-acp-0.32.0` (the exec line). We want the ACP
        // wrapper's version, which sits later under a longer marker, so the
        // marker order in `version_path_markers` becomes the priority.
        let contents = std::fs::read_to_string(&binary).ok()?;
        for marker in self.version_path_markers() {
            if let Some(version) = parse_nix_store_version(&contents, &[marker]) {
                return Some(format!("v{}-acp", version));
            }
        }
        None
    }

    fn version_path_markers(&self) -> &'static [&'static str] {
        match self {
            // Order matters when falling back to scanning wrapper-script
            // contents: ACP-wrapper markers come first so we pick up the
            // claude-agent-acp version instead of the wrapped claude-code
            // executable's version.
            AgentType::ClaudeCode => &["claude-agent-acp", "claude-code-acp", "claude-code"],
            _ => self.binary_names(),
        }
    }
}

/// Extract a `<name>-<version>` Nix store version from a path or text line.
///
/// Used by `detect_agent_version` to recover the upstream version from both
/// the direct binary path and (as a fallback) from wrapper scripts that exec
/// the real binary via a `/nix/store/<hash>-<name>-<version>/bin/<name>` path.
fn parse_nix_store_version(path: &str, markers: &[&str]) -> Option<String> {
    for marker in markers {
        let needle = format!("{}-", marker);
        for after in path.split(&needle).skip(1) {
            let candidate = after.split(|c: char| c == '/' || c.is_whitespace()).next()?;
            // Only accept candidates that begin with a digit — otherwise we
            // pick up `claude-agent-acp-fixed`'s "fixed" or similar suffixes
            // that aren't real versions.
            if candidate.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                return Some(candidate.to_string());
            }
        }
    }
    None
}

impl AgentType {
    /// Get the agent type identifier for the LLM API Proxy
    ///
    /// The proxy uses this to understand which agent it's serving and adjust
    /// its behavior accordingly (e.g., scenario format expectations).
    ///
    /// # Returns
    /// String identifier to pass to `llm-api-proxy test-server --agent-type`
    pub fn proxy_agent_type(&self) -> &'static str {
        match self {
            AgentType::OpenCode => "opencode",
            AgentType::Codex => "codex",
            AgentType::ClaudeCode => "claude-code",
            AgentType::Goose => "goose",
            AgentType::Grok => "grok",
            AgentType::MinimaxCode => "minimax-code",
            // Use the canonical `gemini-cli` key (matches the capability model's
            // software_key + the question-tools registry + the cross-version
            // request archive under agent-requests/gemini-cli/<version>/). Parses to
            // AgentSoftware::Gemini via the `geminicli` alias in from_str_flexible.
            AgentType::Gemini => "gemini-cli",
            // Canonical `qwen` key: matches QuestionAgent::Qwen's software_key and
            // AgentSoftware::Qwen's string; from_str_flexible accepts "qwen"/"qwencode".
            AgentType::Qwen => "qwen",
            // Canonical `copilot` key: matches QuestionAgent::Copilot's software_key
            // and AgentSoftware::Copilot's string; the proxy's tool_profiles has a
            // dedicated Copilot profile (bash/apply_patch/view) + map_copilot_tool_call.
            AgentType::Copilot => "copilot",
            // Canonical `amp` key: matches QuestionAgent::Amp's software_key and
            // AgentSoftware::Amp's string. The proxy uses it to mount the amp
            // RivetKit backend + tag observed requests.
            AgentType::Amp => "amp",
            // Canonical `cursor` key: matches QuestionAgent::Cursor's software_key
            // and AgentSoftware::CursorCli's proxy string. The proxy uses it to
            // mount the cursor_proto Connect/protobuf backend + tag observed
            // requests.
            AgentType::Cursor => "cursor",
            AgentType::MockAgent => "mock-agent",
            // `antigravity` identifies the GUI launcher in AgentSoftware. Use the
            // native CLI's canonical key so the proxy selects its command-tool
            // profile rather than treating the session as a GUI interaction.
            AgentType::AntiGravity => "agy",
            // Canonical `zcode` key: QuestionAgent::Zcode's software_key, and
            // the proxy's ZCode tool profile (Claude's mappings over the tools
            // ZCode declares).
            AgentType::Zcode => "zcode",
        }
    }

    /// Get the preferred API style for this agent type
    ///
    /// # Returns
    /// The API style this agent prefers to use (OpenAI or Anthropic)
    pub fn preferred_api_style(&self) -> crate::config_gen::ApiStyle {
        match self {
            AgentType::OpenCode => crate::config_gen::ApiStyle::OpenAi,
            AgentType::Codex => crate::config_gen::ApiStyle::OpenAi,
            AgentType::ClaudeCode => crate::config_gen::ApiStyle::Anthropic,
            AgentType::Goose => crate::config_gen::ApiStyle::OpenAi,
            AgentType::Grok => crate::config_gen::ApiStyle::OpenAi,
            AgentType::MinimaxCode => crate::config_gen::ApiStyle::Anthropic,
            AgentType::Gemini => crate::config_gen::ApiStyle::OpenAi,
            AgentType::Qwen => crate::config_gen::ApiStyle::OpenAi,
            // Copilot BYOK speaks an OpenAI-compatible Chat Completions surface.
            AgentType::Copilot => crate::config_gen::ApiStyle::OpenAi,
            // Amp speaks its own RivetKit protocol, not OpenAI/Anthropic HTTP; the
            // API style is irrelevant to it. Report OpenAi as a neutral default.
            AgentType::Amp => crate::config_gen::ApiStyle::OpenAi,
            // Cursor speaks its own Connect/protobuf wire, not OpenAI/Anthropic
            // HTTP; the API style is irrelevant to it. Report OpenAi as a neutral
            // default (the cursor_proto mock proxies the leased tool via OpenAI
            // internally anyway).
            AgentType::Cursor => crate::config_gen::ApiStyle::OpenAi,
            AgentType::MockAgent => crate::config_gen::ApiStyle::OpenAi,
            AgentType::AntiGravity => crate::config_gen::ApiStyle::OpenAi,
            AgentType::Zcode => crate::config_gen::ApiStyle::Anthropic,
        }
    }

    /// Model that should be selected via ACP `session/set_model` before the
    /// first prompt, when the agent requires an explicit session model.
    pub fn default_session_model_id(&self) -> Option<&'static str> {
        match self {
            AgentType::Codex => Some("gpt-5.2-codex"),
            _ => None,
        }
    }

    /// Check if this agent type is currently testable
    ///
    /// Some agents have known critical bugs that prevent them from being tested
    /// in the E2E matrix. This method returns `false` for agents with such bugs,
    /// allowing matrix tests to skip them gracefully.
    ///
    /// # Returns
    /// `true` if the agent can be tested, `false` if it has critical bugs
    ///
    /// # Currently All Agents Are Testable
    ///
    /// Note: Goose was previously untestable due to an ACP stdio bug in the
    /// nix-ai-tools goose v1.13.1, fixed by routing through the `goose-local`
    /// wrapper. That wrapper now execs the `goose-default` pin from
    /// nix/agent-versions.nix, which handles ACP stdio correctly.
    pub fn is_testable(&self) -> bool {
        true
    }

    /// Check whether this agent can be launched through the ACP harness.
    ///
    /// Keep production agents aligned with the canonical [`AgentSoftware`]
    /// capability registry. `MockAgent` is the sole test-only exception: it
    /// implements ACP directly but intentionally has no production enum variant.
    pub fn supports_acp(&self) -> bool {
        match self {
            AgentType::MockAgent => true,
            agent => AgentSoftware::try_from(*agent)
                .expect("every production test agent maps to AgentSoftware")
                .supports_acp(),
        }
    }

    /// Check if this agent type supports Native TUI mode
    ///
    /// Native TUI mode runs the agent in its native terminal interface without
    /// the ACP protocol. Events are captured by watching the agent's session file.
    ///
    /// # Returns
    /// `true` if the agent supports Native TUI mode
    ///
    /// # Supported Agents
    /// - OpenCode: Full native TUI support with session file
    /// - ClaudeCode: Full native TUI support with session file
    /// - Codex: Full native TUI support with session file
    /// - Goose: Native TUI support (uses session file or terminal output)
    /// - Grok: Native TUI support (uses session file under ~/.grok/sessions/)
    ///
    /// # Unsupported Agents
    /// - MockAgent: Only works via ACP protocol (no native mode)
    pub fn supports_native_tui(&self) -> bool {
        match self {
            AgentType::OpenCode => true,
            AgentType::Codex => true,
            AgentType::ClaudeCode => true,
            AgentType::Goose => true,
            AgentType::Grok => true,
            // Version-dependent on the host: see
            // `native_tui_host_unavailable_reason`.
            AgentType::MinimaxCode => true,
            AgentType::Gemini => true,
            AgentType::Qwen => true,
            AgentType::Copilot => true,
            AgentType::Amp => true,
            AgentType::Cursor => true,
            AgentType::AntiGravity => true,
            AgentType::Zcode => true,
            AgentType::MockAgent => false, // MockAgent only works via ACP
        }
    }

    /// Why this host cannot drive the agent's native TUI under the recorder
    /// although the harness supports it, or `None` when it can.
    ///
    /// Only MiniMax Code has such a case: 0.7.6 aborts in its `better-sqlite3`
    /// teardown under the recorder before its first model request, every run,
    /// while the window's 0.7.9 runs clean
    /// (issues/2026-11-24-mcode-0-7-6-aborts-in-better-sqlite3-teardown-in-a-third-of-runs.org,
    /// re-measured for MiniMax Code campaign M21). Native-TUI matrix entry
    /// points record a tracked skip on it instead of failing on a known
    /// upstream crash. The probe reads the `mcode` on PATH; an `mcode` whose
    /// version cannot be read is not skipped, so the run reports what is
    /// wrong with it. A launch pinned to an explicit build bypasses PATH and
    /// is not covered by this check.
    pub fn native_tui_host_unavailable_reason(&self) -> Option<String> {
        if !self.supports_native_tui() {
            return Some(format!("{self:?} does not support NativeTuiHarness"));
        }
        const MINIMAX_CODE_RECORDER_ABORT_VERSIONS: &[&str] = &["0.7.6"];
        if *self != AgentType::MinimaxCode {
            return None;
        }
        let program = which::which(self.binary_name()).ok()?;
        let launch = crate::version_matrix::ResolvedAgentLaunch::native(program);
        let version = crate::version_matrix::probe_launch_version(&launch)?;
        MINIMAX_CODE_RECORDER_ABORT_VERSIONS.contains(&version.as_str()).then(|| {
            format!(
                "mcode {version} aborts in its better-sqlite3 teardown under the recorder before \
                 its first model request (issues/2026-11-24-mcode-0-7-6-aborts-in-better-sqlite3-\
                 teardown-in-a-third-of-runs.org); put a later window build (nix/agent-versions.nix \
                 `minimax-code`) first on PATH"
            )
        })
    }

    /// Whether native execution must use the production recorder wrapper.
    ///
    /// Cursor and AntiGravity do not expose a usable provider endpoint override.
    /// Their hermetic native tests therefore need the recorder's `ah agent start`
    /// two-hop, which installs transparent request capture before launching the
    /// real CLI. A direct PTY launch cannot be made equivalent.
    pub fn native_tui_requires_recorder(&self) -> bool {
        matches!(self, AgentType::Cursor | AgentType::AntiGravity)
    }

    /// Get the reason why an agent is not testable, if applicable
    ///
    /// # Returns
    /// `Some(reason)` if the agent is not testable, `None` otherwise
    pub fn untestable_reason(&self) -> Option<&'static str> {
        None
    }

    /// Convert to the core AgentType from ah-core crate.
    ///
    /// This is used when integrating with components that use the core
    /// AgentType (like output matchers and session watchers).
    ///
    /// # Returns
    /// The corresponding `ah_core::observed_events::AgentType`
    pub fn to_ah_core_type(&self) -> ah_core::observed_events::AgentType {
        match self {
            AgentType::OpenCode => ah_core::observed_events::AgentType::OpenCode,
            AgentType::Codex => ah_core::observed_events::AgentType::Codex,
            AgentType::ClaudeCode => ah_core::observed_events::AgentType::ClaudeCode,
            AgentType::Goose => ah_core::observed_events::AgentType::Goose,
            AgentType::Grok => ah_core::observed_events::AgentType::Grok,
            AgentType::MinimaxCode => ah_core::observed_events::AgentType::MinimaxCode,
            // ah_core has no dedicated Gemini variant yet; carry the name through.
            AgentType::Gemini => ah_core::observed_events::AgentType::Unknown("Gemini".to_string()),
            // ah_core has no dedicated Qwen variant yet; carry the name through.
            AgentType::Qwen => ah_core::observed_events::AgentType::Unknown("Qwen".to_string()),
            AgentType::Copilot => ah_core::observed_events::AgentType::Copilot,
            // ah_core has no dedicated Amp variant yet; carry the name through.
            AgentType::Amp => ah_core::observed_events::AgentType::Unknown("Amp".to_string()),
            // ah_core has no dedicated Cursor variant yet; carry the name through.
            AgentType::Cursor => ah_core::observed_events::AgentType::Unknown("Cursor".to_string()),
            AgentType::MockAgent => ah_core::observed_events::AgentType::MockAgent,
            AgentType::AntiGravity => ah_core::observed_events::AgentType::AntiGravity,
            AgentType::Zcode => ah_core::observed_events::AgentType::Zcode,
        }
    }

    /// Get the capabilities for this agent type
    ///
    /// This provides a declarative description of what features and behaviors
    /// this agent type supports, enabling matrix tests to skip incompatible
    /// scenarios or adjust expectations accordingly.
    ///
    /// # Returns
    /// An `AgentCapabilities` struct describing this agent's capabilities
    ///
    /// # Example
    /// ```no_run
    /// use acp_client_runs_scenario::agent_types::AgentType;
    ///
    /// let caps = AgentType::ClaudeCode.capabilities();
    /// if caps.supports_thinking {
    ///     // Run thinking-specific tests
    /// }
    /// ```
    pub fn capabilities(&self) -> AgentCapabilities {
        match self {
            AgentType::OpenCode => AgentCapabilities {
                supports_thinking: false,
                requires_auth: false,
                preferred_api_style: crate::config_gen::ApiStyle::OpenAi,
                supports_multimodal: false,
            },
            AgentType::Codex => AgentCapabilities {
                supports_thinking: false,
                requires_auth: true,
                preferred_api_style: crate::config_gen::ApiStyle::OpenAi,
                supports_multimodal: false,
            },
            AgentType::ClaudeCode => AgentCapabilities {
                supports_thinking: true,
                requires_auth: false,
                preferred_api_style: crate::config_gen::ApiStyle::Anthropic,
                supports_multimodal: true,
            },
            AgentType::Goose => AgentCapabilities {
                supports_thinking: false,
                requires_auth: false,
                preferred_api_style: crate::config_gen::ApiStyle::OpenAi,
                supports_multimodal: false,
            },
            AgentType::Grok => AgentCapabilities {
                supports_thinking: false,
                requires_auth: true,
                preferred_api_style: crate::config_gen::ApiStyle::OpenAi,
                supports_multimodal: false,
            },
            AgentType::MinimaxCode => AgentCapabilities {
                supports_thinking: false,
                // The launcher's custom provider needs no MiniMax account.
                requires_auth: false,
                preferred_api_style: crate::config_gen::ApiStyle::Anthropic,
                // `initialize` advertises image prompts.
                supports_multimodal: true,
            },
            AgentType::Gemini => AgentCapabilities {
                supports_thinking: false,
                requires_auth: false,
                preferred_api_style: crate::config_gen::ApiStyle::OpenAi,
                supports_multimodal: true,
            },
            AgentType::Qwen => AgentCapabilities {
                supports_thinking: false,
                requires_auth: false,
                preferred_api_style: crate::config_gen::ApiStyle::OpenAi,
                supports_multimodal: true,
            },
            AgentType::Copilot => AgentCapabilities {
                supports_thinking: false,
                // BYOK to the mock proxy: no GitHub auth required.
                requires_auth: false,
                preferred_api_style: crate::config_gen::ApiStyle::OpenAi,
                supports_multimodal: false,
            },
            AgentType::Amp => AgentCapabilities {
                supports_thinking: false,
                // The amp backend accepts any Bearer token (auth-bypass user); no
                // real Sourcegraph auth is required against the mock proxy.
                requires_auth: false,
                preferred_api_style: crate::config_gen::ApiStyle::OpenAi,
                supports_multimodal: false,
            },
            AgentType::Cursor => AgentCapabilities {
                supports_thinking: false,
                // File-credentials + CURSOR_AUTH_TOKEN pass cursor's auth gate
                // against the connect-redirected cursor_proto mock; no real Cursor
                // auth is required.
                requires_auth: false,
                preferred_api_style: crate::config_gen::ApiStyle::OpenAi,
                supports_multimodal: false,
            },
            AgentType::MockAgent => AgentCapabilities {
                supports_thinking: true,
                requires_auth: false,
                preferred_api_style: crate::config_gen::ApiStyle::OpenAi,
                supports_multimodal: true,
            },
            AgentType::AntiGravity => AgentCapabilities {
                supports_thinking: false,
                requires_auth: false,
                preferred_api_style: crate::config_gen::ApiStyle::OpenAi,
                supports_multimodal: false,
            },
            AgentType::Zcode => AgentCapabilities {
                supports_thinking: false,
                requires_auth: false,
                preferred_api_style: crate::config_gen::ApiStyle::Anthropic,
                supports_multimodal: false,
            },
        }
    }

    /// ACP `authenticate` method to call before creating a session.
    ///
    /// Agents with `requires_auth=true` still differ in how they surface
    /// credentials. Codex reads the API key through its ACP auth method, while
    /// Grok v0.2.73 must discover a usable cached token or API key in its own
    /// startup state before `session/new`.
    pub fn acp_authenticate_method_id(&self) -> Option<&'static str> {
        match self {
            AgentType::Codex => Some("codex-api-key"),
            _ => None,
        }
    }

    /// Agent-specific `session/new` extension metadata.
    ///
    /// Grok v0.2.73 does not accept auth-method selection through this field;
    /// passing `_meta.auth_method_id` or related variants still leaves
    /// `session/new` failing with `no auth method id provided` when the cached
    /// auth state is unusable. The matrix therefore gates Grok on a separate
    /// non-interactive credential preflight and keeps required M11 cells strict.
    pub fn acp_new_session_meta(&self) -> Option<serde_json::Value> {
        None
    }
}

/// Trait defining behavioral characteristics of an ACP agent
///
/// Different agent implementations may have different levels of spec compliance
/// or quirks. This trait allows test infrastructure to adapt expectations based
/// on the agent being tested.
pub trait AgentBehavior: Send + Sync {
    /// Get the expected stop reason when a session is cancelled
    ///
    /// Per ACP spec, agents MUST return `StopReason::Cancelled` when a client
    /// sends `session/cancel`. However, some agents (like OpenCode) currently
    /// return `StopReason::EndTurn` instead.
    ///
    /// # Returns
    /// The expected `StopReason` for cancellation with this agent
    fn expected_cancellation_stop_reason(&self) -> StopReason;

    /// Check if this agent emits CurrentModeUpdate notifications
    ///
    /// Per ACP spec, agents should emit `SessionUpdate::CurrentModeUpdate`
    /// when the mode changes. Some agents don't implement this yet.
    ///
    /// # Returns
    /// `true` if the agent emits mode updates, `false` otherwise
    fn emits_mode_updates(&self) -> bool;

    /// Check if this agent sends permission requests proactively
    ///
    /// Some agents only send `session/request_permission` when they're about
    /// to execute an operation. Others might send it proactively for planning
    /// purposes. This affects test expectations.
    ///
    /// # Returns
    /// `true` if permission requests are sent proactively, `false` if only on actual operations
    fn emits_permission_requests_proactively(&self) -> bool;

    /// Get a list of known quirks or spec deviations for this agent
    ///
    /// This is primarily for documentation and debugging purposes. It returns
    /// a list of human-readable strings describing known behavioral differences
    /// from the ACP specification.
    ///
    /// # Returns
    /// Vector of strings describing known quirks
    fn known_quirks(&self) -> Vec<&'static str>;
}

/// Behavior implementation for OpenCode agent
///
/// OpenCode has several known deviations from the ACP spec that tests must
/// account for. This implementation documents and codifies those deviations.
pub struct OpenCodeBehavior;

impl AgentBehavior for OpenCodeBehavior {
    fn expected_cancellation_stop_reason(&self) -> StopReason {
        // OpenCode currently returns EndTurn instead of Cancelled
        // This is a known deviation from the ACP spec
        StopReason::EndTurn
    }

    fn emits_mode_updates(&self) -> bool {
        // OpenCode does not emit CurrentModeUpdate notifications
        false
    }

    fn emits_permission_requests_proactively(&self) -> bool {
        // OpenCode only sends permission requests when actually about to execute
        false
    }

    fn known_quirks(&self) -> Vec<&'static str> {
        vec![
            "Returns StopReason::EndTurn instead of Cancelled on cancellation",
            "Does not emit CurrentModeUpdate notifications",
            "Permission requests only sent for actual operations, not planning",
        ]
    }
}

/// Behavior implementation for Codex agent
///
/// Codex is accessed via the codex-acp wrapper from nix-ai-tools.
/// Quirks will be documented as discovered during testing.
pub struct CodexBehavior;

impl AgentBehavior for CodexBehavior {
    fn expected_cancellation_stop_reason(&self) -> StopReason {
        // Assume spec-compliant for now - will update if quirks discovered
        StopReason::Cancelled
    }

    fn emits_mode_updates(&self) -> bool {
        // Assume spec-compliant for now - will update if quirks discovered
        true
    }

    fn emits_permission_requests_proactively(&self) -> bool {
        // Assume spec-compliant for now - will update if quirks discovered
        true
    }

    fn known_quirks(&self) -> Vec<&'static str> {
        // No known quirks yet - will document as discovered
        vec![]
    }
}

/// Behavior implementation for Claude Code agent
///
/// Claude Code is accessed via the claude-agent-acp wrapper from nix-ai-tools.
/// It uses Anthropic's native API style.
pub struct ClaudeCodeBehavior;

impl AgentBehavior for ClaudeCodeBehavior {
    fn expected_cancellation_stop_reason(&self) -> StopReason {
        // Assume spec-compliant for now - will update if quirks discovered
        StopReason::Cancelled
    }

    fn emits_mode_updates(&self) -> bool {
        // Assume spec-compliant for now - will update if quirks discovered
        true
    }

    fn emits_permission_requests_proactively(&self) -> bool {
        // Assume spec-compliant for now - will update if quirks discovered
        true
    }

    fn known_quirks(&self) -> Vec<&'static str> {
        // No known quirks yet - will document as discovered
        vec![]
    }
}

/// Behavior implementation for Grok Build CLI agent
///
/// Grok is xAI's terminal coding agent with native ACP support via
/// `grok agent stdio`. Quirks will be documented as discovered during testing.
pub struct GrokBehavior;

impl AgentBehavior for GrokBehavior {
    fn expected_cancellation_stop_reason(&self) -> StopReason {
        // Assume spec-compliant for now - will update if quirks discovered
        StopReason::Cancelled
    }

    fn emits_mode_updates(&self) -> bool {
        // Assume spec-compliant for now - will update if quirks discovered
        true
    }

    fn emits_permission_requests_proactively(&self) -> bool {
        // Grok uses --always-approve in automation; proactive permission
        // requests are suppressed when permission_mode is always-approve.
        false
    }

    fn known_quirks(&self) -> Vec<&'static str> {
        vec![
            "Requires usable pre-seeded credentials or a Grok API-key env var for non-interactive ACP",
            "Uses both /v1/responses and /v1/chat/completions inference paths",
            "ACP flags (--no-leader, --cli-chat-proxy-base-url) must precede stdio subcommand",
        ]
    }
}

/// Behavior implementation for MiniMax Code
///
/// MiniMax Code serves ACP over stdio (`mcode acp`, `@agentclientprotocol/sdk`
/// 1.3.0). The launcher runs it with `permissionMode: bypassPermissions`, so
/// it asks for no approvals.
pub struct MinimaxCodeBehavior;

impl AgentBehavior for MinimaxCodeBehavior {
    fn expected_cancellation_stop_reason(&self) -> StopReason {
        StopReason::Cancelled
    }

    fn emits_mode_updates(&self) -> bool {
        // `session/new` returns modes and the agent reports changes with
        // `current_mode_update` (spec § ACP).
        true
    }

    fn emits_permission_requests_proactively(&self) -> bool {
        false
    }

    fn known_quirks(&self) -> Vec<&'static str> {
        vec![
            "0.7.6 aborts with SIGABRT in better-sqlite3 teardown in about a third of runs, \
             including at exit after a completed prompt \
             (issues/2026-11-24-mcode-0-7-6-aborts-in-better-sqlite3-teardown-in-a-third-of-runs.org)",
            "Sends POST /v1/messages/count_tokens before each turn",
        ]
    }
}

/// Behavior implementation for Goose agent
///
/// Goose is Block's agent with native ACP support via 'goose acp' subcommand.
///
/// # Version Notes
///
/// **Fixed: ACP Stdio Communication Bug**
///
/// The nix-ai-tools goose binary (v1.13.1) had a critical bug where the `goose acp`
/// command did not respond to ACP requests sent via stdio. This was resolved by
/// routing through the `goose-local` wrapper instead.
///
/// The wrapper now execs `goose-versions.${agentVersions.goose-default}` — the
/// pin from nix/agent-versions.nix, asserted by
/// `goose_on_path_matches_flake_pin` — which handles ACP stdio correctly:
/// - Reads JSON-RPC messages from stdin
/// - Responds with proper ACP protocol responses to stdout
/// - Successfully completes the ACP handshake
///
/// `goose-local` is defined in nix/package-sets/tools.nix.
pub struct GooseBehavior;

impl AgentBehavior for GooseBehavior {
    fn expected_cancellation_stop_reason(&self) -> StopReason {
        // Assume spec-compliant for now - will update if quirks discovered
        StopReason::Cancelled
    }

    fn emits_mode_updates(&self) -> bool {
        // Assume spec-compliant for now - will update if quirks discovered
        true
    }

    fn emits_permission_requests_proactively(&self) -> bool {
        // Assume spec-compliant for now - will update if quirks discovered
        true
    }

    fn known_quirks(&self) -> Vec<&'static str> {
        // No known quirks - using vendor v1.19.0 via goose-local wrapper
        // (nix-ai-tools v1.13.1 had ACP stdio bug, fixed by using vendor)
        vec![]
    }
}

/// Behavior implementation for spec-compliant mock agent
///
/// This represents the ideal ACP agent that follows all spec requirements.
/// It's useful for testing the test infrastructure itself.
pub struct MockAgentBehavior;

impl AgentBehavior for MockAgentBehavior {
    fn expected_cancellation_stop_reason(&self) -> StopReason {
        // Spec-compliant agents must return Cancelled
        StopReason::Cancelled
    }

    fn emits_mode_updates(&self) -> bool {
        // Spec-compliant agents emit mode updates
        true
    }

    fn emits_permission_requests_proactively(&self) -> bool {
        // Spec allows proactive permission requests
        true
    }

    fn known_quirks(&self) -> Vec<&'static str> {
        // No quirks - this is the reference implementation
        vec![]
    }
}

/// Behavior implementation for AntiGravity agent
pub struct AntiGravityBehavior;

impl AgentBehavior for AntiGravityBehavior {
    fn expected_cancellation_stop_reason(&self) -> StopReason {
        StopReason::Cancelled
    }

    fn emits_mode_updates(&self) -> bool {
        true
    }

    fn emits_permission_requests_proactively(&self) -> bool {
        true
    }

    fn known_quirks(&self) -> Vec<&'static str> {
        vec![]
    }
}

/// Factory function to get the behavior for a given agent type
///
/// This function maps agent types to their corresponding behavior implementations.
///
/// # Arguments
/// * `agent_type` - The type of agent to get behavior for
///
/// # Returns
/// A boxed trait object implementing `AgentBehavior` for the given agent type
///
/// # Example
/// ```no_run
/// use acp_client_runs_scenario::agent_types::{AgentType, get_agent_behavior};
///
/// let behavior = get_agent_behavior(AgentType::OpenCode);
/// let stop_reason = behavior.expected_cancellation_stop_reason();
/// ```
pub fn get_agent_behavior(agent_type: AgentType) -> Box<dyn AgentBehavior> {
    match agent_type {
        AgentType::OpenCode => Box::new(OpenCodeBehavior),
        AgentType::Codex => Box::new(CodexBehavior),
        AgentType::ClaudeCode => Box::new(ClaudeCodeBehavior),
        AgentType::Goose => Box::new(GooseBehavior),
        AgentType::Grok => Box::new(GrokBehavior),
        AgentType::MinimaxCode => Box::new(MinimaxCodeBehavior),
        // Gemini is exercised only through its native TUI here (RA-Gemini); the
        // generic behavior is sufficient for that path.
        AgentType::Gemini => Box::new(OpenCodeBehavior),
        // Qwen (Gemini-CLI fork) is likewise exercised only through its native TUI
        // here (RA-Qwen); the generic behavior is sufficient for that path.
        AgentType::Qwen => Box::new(OpenCodeBehavior),
        // Copilot is exercised only through its native TUI here (RA-Copilot); the
        // generic behavior is sufficient for that path.
        AgentType::Copilot => Box::new(OpenCodeBehavior),
        // Amp is exercised only through its native TUI here (RA-Amp); the generic
        // behavior is sufficient for that path.
        AgentType::Amp => Box::new(OpenCodeBehavior),
        // Cursor is exercised only through its native TUI here (RA-Cursor); the
        // generic behavior is sufficient for that path.
        AgentType::Cursor => Box::new(OpenCodeBehavior),
        AgentType::MockAgent => Box::new(MockAgentBehavior),
        AgentType::AntiGravity => Box::new(AntiGravityBehavior),
        // ZCode is exercised only through its native TUI; the generic
        // behavior is sufficient for that path.
        AgentType::Zcode => Box::new(OpenCodeBehavior),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_agent_type_test_log(name: &str, content: &str) -> std::path::PathBuf {
        let log_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-logs/agent-types");
        std::fs::create_dir_all(&log_dir).expect("create agent-type test log directory");
        let log_path = log_dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
        std::fs::write(&log_path, content).expect("write agent-type test log");
        log_path
    }

    /// Verifies AgentType default is OpenCode.
    #[test]
    fn test_agent_type_defaults() {
        let agent = AgentType::default();
        assert_eq!(agent, AgentType::OpenCode);
    }

    /// Tests binary_name returns correct executable for each agent type.
    #[test]
    fn test_agent_type_binary_names() {
        assert_eq!(AgentType::OpenCode.binary_name(), "opencode-local");
        assert_eq!(AgentType::Codex.binary_name(), "codex-acp");
        assert_eq!(AgentType::ClaudeCode.binary_name(), "claude-agent-acp");
        assert_eq!(
            AgentType::ClaudeCode.binary_names(),
            ["claude-agent-acp", "claude-code-acp"],
            "ClaudeCode should accept the current wrapper and the legacy executable alias"
        );
        let goose_binaries = AgentType::Goose.binary_names();
        assert_eq!(goose_binaries[0], "goose-local");
        assert!(goose_binaries.contains(&"goose"));
        assert_eq!(AgentType::MockAgent.binary_name(), "mock-agent");
    }

    /// Verifies acp_args returns correct subcommand arguments per agent.
    #[test]
    fn test_agent_type_acp_args() {
        assert_eq!(AgentType::OpenCode.acp_args(), vec!["acp"]);
        // MockAgent doesn't use acp subcommand - it needs --scenario <path> instead
        assert_eq!(AgentType::MockAgent.acp_args(), Vec::<&str>::new());
    }

    /// Tests that only MockAgent requires scenario path argument.
    #[test]
    fn test_agent_requires_scenario_arg() {
        // Only MockAgent requires scenario path argument
        assert!(AgentType::MockAgent.requires_scenario_arg());
        assert!(!AgentType::OpenCode.requires_scenario_arg());
        assert!(!AgentType::Codex.requires_scenario_arg());
        assert!(!AgentType::ClaudeCode.requires_scenario_arg());
        assert!(!AgentType::Goose.requires_scenario_arg());
        assert!(!AgentType::Grok.requires_scenario_arg());
    }

    /// Verifies production agents require proxy; MockAgent does not.
    #[test]
    fn test_agent_requires_proxy() {
        // MockAgent doesn't need proxy (it IS the mock)
        assert!(!AgentType::MockAgent.requires_proxy());
        // Production agents need proxy to mock LLM responses
        assert!(AgentType::OpenCode.requires_proxy());
        assert!(AgentType::Codex.requires_proxy());
        assert!(AgentType::ClaudeCode.requires_proxy());
        assert!(AgentType::Goose.requires_proxy());
        assert!(AgentType::Grok.requires_proxy());
    }

    /// Tests proxy_agent_type returns correct proxy identifier strings.
    #[test]
    fn test_agent_type_proxy_identifiers() {
        assert_eq!(AgentType::OpenCode.proxy_agent_type(), "opencode");
        assert_eq!(AgentType::MockAgent.proxy_agent_type(), "mock-agent");
    }

    /// The native AntiGravity CLI must not be confused with its GUI launcher.
    #[test]
    fn antigravity_proxy_identifier_selects_native_cli() {
        let proxy_key = AgentType::AntiGravity.proxy_agent_type();
        let parsed = AgentSoftware::from_str_flexible(proxy_key);
        let log_path = write_agent_type_test_log(
            "antigravity-proxy-identifier",
            &format!("proxy_key={proxy_key:?}\nparsed={parsed:?}\n"),
        );
        let failure_hint = format!("full test log: {}", log_path.display());

        assert_eq!(proxy_key, "agy", "{failure_hint}");
        assert_eq!(parsed, Some(AgentSoftware::AntiGravity), "{failure_hint}");
        assert_ne!(parsed, Some(AgentSoftware::Antigravity), "{failure_hint}");
    }

    /// Verifies OpenCodeBehavior quirks: EndTurn on cancel, no mode updates.
    #[test]
    fn test_opencode_behavior() {
        let behavior = OpenCodeBehavior;

        assert_eq!(
            behavior.expected_cancellation_stop_reason(),
            StopReason::EndTurn
        );
        assert!(!behavior.emits_mode_updates());
        assert!(!behavior.emits_permission_requests_proactively());
        assert!(!behavior.known_quirks().is_empty());
    }

    /// Tests MockAgentBehavior is spec-compliant with proper cancellation.
    #[test]
    fn test_mock_agent_behavior() {
        let behavior = MockAgentBehavior;

        assert_eq!(
            behavior.expected_cancellation_stop_reason(),
            StopReason::Cancelled
        );
        assert!(behavior.emits_mode_updates());
        assert!(behavior.emits_permission_requests_proactively());
        assert!(behavior.known_quirks().is_empty());
    }

    /// Tests get_agent_behavior factory returns correct behavior per type.
    #[test]
    fn test_get_agent_behavior_factory() {
        let opencode_behavior = get_agent_behavior(AgentType::OpenCode);
        assert_eq!(
            opencode_behavior.expected_cancellation_stop_reason(),
            StopReason::EndTurn
        );

        let mock_behavior = get_agent_behavior(AgentType::MockAgent);
        assert_eq!(
            mock_behavior.expected_cancellation_stop_reason(),
            StopReason::Cancelled
        );
    }

    /// Verifies AgentBehavior trait objects work polymorphically.
    #[test]
    fn test_agent_behavior_trait_object() {
        // Test that we can use trait objects polymorphically
        let behaviors: Vec<Box<dyn AgentBehavior>> =
            vec![Box::new(OpenCodeBehavior), Box::new(MockAgentBehavior)];

        assert_eq!(behaviors.len(), 2);

        // Verify they have different cancellation behaviors
        assert_ne!(
            behaviors[0].expected_cancellation_stop_reason(),
            behaviors[1].expected_cancellation_stop_reason()
        );
    }

    /// Ensures OpenCode quirks document EndTurn, Mode, and Permission issues.
    #[test]
    fn test_opencode_quirks_documented() {
        let behavior = OpenCodeBehavior;
        let quirks = behavior.known_quirks();

        // Verify all major quirks are documented
        assert!(quirks.iter().any(|q| q.contains("EndTurn")));
        assert!(quirks.iter().any(|q| q.contains("CurrentModeUpdate")));
        assert!(quirks.iter().any(|q| q.contains("Permission")));
    }

    /// Verifies capabilities are properly defined for all agent types.
    #[test]
    fn test_agent_capabilities_all_agents() {
        // Verify capabilities are defined for all agent types
        let agents = [
            AgentType::OpenCode,
            AgentType::Codex,
            AgentType::ClaudeCode,
            AgentType::Goose,
            AgentType::Grok,
            AgentType::MockAgent,
            AgentType::AntiGravity,
        ];

        for agent_type in agents {
            let caps = agent_type.capabilities();

            // Verify capabilities struct is properly populated
            // (just checking it doesn't panic and returns reasonable values)
            match agent_type {
                AgentType::ClaudeCode => {
                    assert!(caps.supports_thinking, "ClaudeCode should support thinking");
                    assert!(
                        caps.supports_multimodal,
                        "ClaudeCode should support multimodal"
                    );
                    assert_eq!(
                        caps.preferred_api_style,
                        crate::config_gen::ApiStyle::Anthropic
                    );
                }
                AgentType::Codex => {
                    assert!(caps.requires_auth, "Codex should require authentication");
                    assert_eq!(
                        caps.preferred_api_style,
                        crate::config_gen::ApiStyle::OpenAi
                    );
                }
                AgentType::Grok => {
                    assert!(caps.requires_auth, "Grok should require authentication");
                    assert_eq!(
                        caps.preferred_api_style,
                        crate::config_gen::ApiStyle::OpenAi
                    );
                }
                AgentType::OpenCode => {
                    assert!(!caps.supports_thinking, "OpenCode doesn't support thinking");
                    assert!(!caps.requires_auth, "OpenCode doesn't require auth");
                }
                AgentType::MockAgent => {
                    // MockAgent is spec-compliant so should support everything
                    assert!(caps.supports_thinking);
                    assert!(caps.supports_multimodal);
                }
                AgentType::AntiGravity => {
                    assert!(
                        !caps.supports_thinking,
                        "AntiGravity doesn't support thinking"
                    );
                    assert!(!caps.requires_auth, "AntiGravity doesn't require auth");
                }
                _ => {
                    // Just verify we can get capabilities for all types
                }
            }
        }
    }

    /// Tests only ClaudeCode and MockAgent support thinking blocks.
    #[test]
    fn test_agent_capabilities_thinking_support() {
        // Only Anthropic-based agents should support thinking blocks
        assert!(
            AgentType::ClaudeCode.capabilities().supports_thinking,
            "ClaudeCode should support thinking"
        );
        assert!(
            AgentType::MockAgent.capabilities().supports_thinking,
            "MockAgent should support thinking (spec-compliant)"
        );

        assert!(
            !AgentType::OpenCode.capabilities().supports_thinking,
            "OpenCode should not support thinking"
        );
        assert!(
            !AgentType::Codex.capabilities().supports_thinking,
            "Codex should not support thinking"
        );
        assert!(
            !AgentType::Goose.capabilities().supports_thinking,
            "Goose should not support thinking"
        );
        assert!(
            !AgentType::Grok.capabilities().supports_thinking,
            "Grok should not support thinking"
        );
        assert!(
            !AgentType::AntiGravity.capabilities().supports_thinking,
            "AntiGravity should not support thinking"
        );
    }

    /// Verifies only Codex and Grok require explicit authentication.
    #[test]
    fn test_agent_capabilities_auth_requirements() {
        // Codex and Grok require explicit authentication for non-interactive use
        assert!(
            AgentType::Codex.capabilities().requires_auth,
            "Codex requires authentication"
        );
        assert!(
            AgentType::Grok.capabilities().requires_auth,
            "Grok requires authentication"
        );

        assert!(
            !AgentType::OpenCode.capabilities().requires_auth,
            "OpenCode doesn't require auth"
        );
        assert!(
            !AgentType::ClaudeCode.capabilities().requires_auth,
            "ClaudeCode doesn't require auth"
        );
        assert!(
            !AgentType::Goose.capabilities().requires_auth,
            "Goose doesn't require auth"
        );
        assert!(
            !AgentType::MockAgent.capabilities().requires_auth,
            "MockAgent doesn't require auth"
        );
        assert!(
            !AgentType::AntiGravity.capabilities().requires_auth,
            "AntiGravity doesn't require auth"
        );
    }

    /// Verifies agents that require ACP authentication select the concrete
    /// request shape their native ACP server accepts.
    #[test]
    fn test_acp_auth_method_ids() {
        assert_eq!(
            AgentType::Codex.acp_authenticate_method_id(),
            Some("codex-api-key")
        );
        assert_eq!(AgentType::Grok.acp_authenticate_method_id(), None);
        assert_eq!(AgentType::Grok.acp_new_session_meta(), None);
        assert_eq!(AgentType::OpenCode.acp_authenticate_method_id(), None);
        assert_eq!(AgentType::OpenCode.acp_new_session_meta(), None);
        assert_eq!(AgentType::ClaudeCode.acp_authenticate_method_id(), None);
        assert_eq!(AgentType::ClaudeCode.acp_new_session_meta(), None);
        assert_eq!(AgentType::Goose.acp_authenticate_method_id(), None);
        assert_eq!(AgentType::Goose.acp_new_session_meta(), None);
        assert_eq!(AgentType::MockAgent.acp_authenticate_method_id(), None);
        assert_eq!(AgentType::MockAgent.acp_new_session_meta(), None);
    }

    /// Verifies only agents that need explicit ACP model selection declare it.
    #[test]
    fn test_default_session_model_id() {
        assert_eq!(
            AgentType::Codex.default_session_model_id(),
            Some("gpt-5.2-codex")
        );
        assert_eq!(AgentType::OpenCode.default_session_model_id(), None);
        assert_eq!(AgentType::ClaudeCode.default_session_model_id(), None);
        assert_eq!(AgentType::Goose.default_session_model_id(), None);
        assert_eq!(AgentType::MockAgent.default_session_model_id(), None);
        assert_eq!(AgentType::AntiGravity.default_session_model_id(), None);
    }

    /// Ensures capabilities API style matches preferred_api_style method.
    #[test]
    fn test_agent_capabilities_api_style_matches_preferred() {
        // Verify capabilities.preferred_api_style matches AgentType.preferred_api_style()
        let agents = [
            AgentType::OpenCode,
            AgentType::Codex,
            AgentType::ClaudeCode,
            AgentType::Goose,
            AgentType::Grok,
            AgentType::MockAgent,
            AgentType::AntiGravity,
        ];

        for agent_type in agents {
            assert_eq!(
                agent_type.capabilities().preferred_api_style,
                agent_type.preferred_api_style(),
                "Capabilities API style should match preferred_api_style() for {:?}",
                agent_type
            );
        }
    }

    /// Tests all agents are testable with no untestable_reason.
    #[test]
    fn test_agent_testability() {
        // Test is_testable() and untestable_reason() for all agent types
        let agents = [
            AgentType::OpenCode,
            AgentType::Codex,
            AgentType::ClaudeCode,
            AgentType::Goose,
            AgentType::Grok,
            AgentType::MockAgent,
            AgentType::AntiGravity,
        ];

        // All agents should be testable
        for agent in agents {
            assert!(agent.is_testable(), "Agent {:?} should be testable", agent);
            assert!(
                agent.untestable_reason().is_none(),
                "Agent {:?} should have no untestable reason",
                agent
            );
        }

        // Count testable agents
        let testable_count = agents.iter().filter(|a| a.is_testable()).count();
        assert_eq!(testable_count, 7, "All 7 agents should be testable");
    }

    /// Verifies Grok ACP launch metadata matches the Grok Build spec.
    #[test]
    fn test_grok_acp_launch_metadata() {
        assert_eq!(AgentType::Grok.binary_name(), "grok");
        assert_eq!(AgentType::Grok.binary_names(), ["grok"]);
        assert_eq!(AgentType::Grok.acp_args(), vec!["agent", "stdio"]);
        assert_eq!(AgentType::Grok.proxy_agent_type(), "grok");
        assert_eq!(
            AgentType::from(ah_domain_types::AgentSoftware::Grok),
            AgentType::Grok
        );
        assert_eq!(
            AgentSoftware::try_from(AgentType::Grok).unwrap(),
            AgentSoftware::Grok
        );
    }

    /// Verifies Goose prefers goose-local while accepting a bare `goose`.
    #[test]
    fn test_goose_uses_local_wrapper() {
        // Prefer the local wrapper when it exists, but allow environments where
        // the ACP-capable binary is installed under the bare name `goose`.
        let binary_names = AgentType::Goose.binary_names();
        assert_eq!(
            binary_names[0], "goose-local",
            "Goose should keep goose-local as the preferred wrapper"
        );
        assert!(
            binary_names.contains(&"goose"),
            "Goose should fall back to a bare `goose` on PATH"
        );
    }
}
