// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent-related domain types
//!
//! Types related to AI agents, models, and their configurations.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use crate::experimental_features::ExperimentalFeature;

/// A session title uses the first nonblank prompt line, with Markdown heading
/// markers removed and a character (not byte) limit. Shared by launch and the
/// first prompt of an empty ACP session.
pub fn session_prompt_title(prompt: &str) -> Option<String> {
    let line = prompt
        .lines()
        .map(|line| line.trim().trim_start_matches('#').trim())
        .find(|line| !line.is_empty())?;
    let mut title: String = line.chars().take(160).collect();
    if line.chars().count() > 160 {
        title.push('…');
    }
    Some(title)
}

/// Supported agent software types
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "clap", derive(clap::ValueEnum))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub enum AgentSoftware {
    /// OpenAI Codex CLI agent
    Codex,
    /// Anthropic Claude Code agent
    Claude,
    /// GitHub Copilot CLI agent
    Copilot,
    /// Google Gemini CLI agent
    Gemini,
    /// OpenCode agent
    Opencode,
    /// Qwen Code agent
    Qwen,
    /// Cursor CLI agent
    CursorCli,
    /// Cursor GUI agent
    Cursor,
    /// Goose agent
    Goose,
    /// xAI Grok Build CLI agent
    Grok,
    /// Sourcegraph Amp Code agent
    Amp,
    /// Meta Muse Code CLI agent (`muse`): native TUI plus the MSP session host
    /// (`muse serve`); no ACP endpoint (specs/3rd-Party-Agents/Muse.md).
    #[cfg_attr(feature = "clap", value(alias = "muse-code"))]
    Muse,
    /// Z.ai ZCode CLI agent (`zcode`): native TUI plus headless `--prompt`
    /// runs; no ACP endpoint (upstream removed its `acp` command,
    /// specs/3rd-Party-Agents/Zai-ZCode.md § Integration Path Decision).
    #[cfg_attr(feature = "clap", value(alias = "z-code", alias = "zai-zcode"))]
    Zcode,
    /// MiniMax Code CLI agent (`mcode`): native TUI, headless `mcode exec`
    /// runs and an ACP server over stdio (`mcode acp`)
    /// (specs/3rd-Party-Agents/MiniMax-Code.md § Integration Path Decision).
    #[cfg_attr(feature = "clap", value(name = "minimax-code", alias = "mcode"))]
    MinimaxCode,
    /// AntiGravity CLI agent
    #[cfg_attr(feature = "clap", value(name = "agy", alias = "anti-gravity"))]
    AntiGravity,
    /// Antigravity GUI launcher agent
    Antigravity,
    /// ACP client (bridges to external ACP agents)
    Acp,
    /// Cloud-based Codex (via browser automation)
    CloudCodex,
    /// Cloud-based Copilot (via browser automation)
    CloudCopilot,
    /// Cloud-based Cursor (via browser automation)
    CloudCursor,
    /// Cloud-based Jules (via browser automation)
    CloudJules,
}

/// Matching rule used by the canonical [`AgentSoftware`] alias registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AgentSoftwareAliasMatch {
    /// Compare case-insensitively before punctuation normalization.
    Exact,
    /// Compare after lowercasing and removing `-` and `_`.
    Normalized,
}

/// One executable alias-to-software mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AgentSoftwareAlias {
    pub alias: &'static str,
    pub software: AgentSoftware,
    pub match_rule: AgentSoftwareAliasMatch,
}

const AGENT_SOFTWARE_ALIASES: &[AgentSoftwareAlias] = &[
    // `anti-gravity` is the historical clap alias for the CLI. It must be
    // checked before punctuation normalization, which would collide with the
    // distinct `antigravity` GUI integration.
    AgentSoftwareAlias {
        alias: "anti-gravity",
        software: AgentSoftware::AntiGravity,
        match_rule: AgentSoftwareAliasMatch::Exact,
    },
    AgentSoftwareAlias {
        alias: "codex",
        software: AgentSoftware::Codex,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    AgentSoftwareAlias {
        alias: "codexacp",
        software: AgentSoftware::Codex,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    AgentSoftwareAlias {
        alias: "claude",
        software: AgentSoftware::Claude,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    AgentSoftwareAlias {
        alias: "claudecode",
        software: AgentSoftware::Claude,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    AgentSoftwareAlias {
        alias: "claudecodeacp",
        software: AgentSoftware::Claude,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    AgentSoftwareAlias {
        alias: "copilot",
        software: AgentSoftware::Copilot,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    AgentSoftwareAlias {
        alias: "githubcopilot",
        software: AgentSoftware::Copilot,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    AgentSoftwareAlias {
        alias: "gemini",
        software: AgentSoftware::Gemini,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    AgentSoftwareAlias {
        alias: "geminicli",
        software: AgentSoftware::Gemini,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    AgentSoftwareAlias {
        alias: "googlegemini",
        software: AgentSoftware::Gemini,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    AgentSoftwareAlias {
        alias: "opencode",
        software: AgentSoftware::Opencode,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    AgentSoftwareAlias {
        alias: "opencodelocal",
        software: AgentSoftware::Opencode,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    AgentSoftwareAlias {
        alias: "qwen",
        software: AgentSoftware::Qwen,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    AgentSoftwareAlias {
        alias: "qwencode",
        software: AgentSoftware::Qwen,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    AgentSoftwareAlias {
        alias: "cursor",
        software: AgentSoftware::CursorCli,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    AgentSoftwareAlias {
        alias: "cursorcli",
        software: AgentSoftware::CursorCli,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    AgentSoftwareAlias {
        alias: "cursoragent",
        software: AgentSoftware::CursorCli,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    AgentSoftwareAlias {
        alias: "cursorgui",
        software: AgentSoftware::Cursor,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    AgentSoftwareAlias {
        alias: "cursorapp",
        software: AgentSoftware::Cursor,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    AgentSoftwareAlias {
        alias: "goose",
        software: AgentSoftware::Goose,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    AgentSoftwareAlias {
        alias: "grok",
        software: AgentSoftware::Grok,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    AgentSoftwareAlias {
        alias: "grokbuild",
        software: AgentSoftware::Grok,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    AgentSoftwareAlias {
        alias: "amp",
        software: AgentSoftware::Amp,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    AgentSoftwareAlias {
        alias: "ampcode",
        software: AgentSoftware::Amp,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    AgentSoftwareAlias {
        alias: "muse",
        software: AgentSoftware::Muse,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    AgentSoftwareAlias {
        alias: "musecode",
        software: AgentSoftware::Muse,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    // `z-code` normalizes to `zcode`. `zai` and `glm` are deliberately not
    // aliases: they name the provider and its models, which OpenCode serves
    // too (specs/3rd-Party-Agents/Zai-ZCode.md § Integration Path Decision).
    AgentSoftwareAlias {
        alias: "zcode",
        software: AgentSoftware::Zcode,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    AgentSoftwareAlias {
        alias: "zaizcode",
        software: AgentSoftware::Zcode,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    // `minimax-code` normalizes to `minimaxcode`; `mcode` is the binary.
    // `minimax` alone is deliberately not an alias: it names the provider
    // (`ProviderFamily::MiniMax`, `KeyPlan::Minimax`), which OpenCode serves
    // too (specs/3rd-Party-Agents/MiniMax-Code.md § Integration Path Decision).
    AgentSoftwareAlias {
        alias: "minimaxcode",
        software: AgentSoftware::MinimaxCode,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    AgentSoftwareAlias {
        alias: "mcode",
        software: AgentSoftware::MinimaxCode,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    AgentSoftwareAlias {
        alias: "agy",
        software: AgentSoftware::AntiGravity,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    AgentSoftwareAlias {
        alias: "agycli",
        software: AgentSoftware::AntiGravity,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    AgentSoftwareAlias {
        alias: "antigravitycli",
        software: AgentSoftware::AntiGravity,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    AgentSoftwareAlias {
        alias: "antigravity",
        software: AgentSoftware::Antigravity,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    AgentSoftwareAlias {
        alias: "antigravitygui",
        software: AgentSoftware::Antigravity,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    AgentSoftwareAlias {
        alias: "antigravitylauncher",
        software: AgentSoftware::Antigravity,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    AgentSoftwareAlias {
        alias: "acp",
        software: AgentSoftware::Acp,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    AgentSoftwareAlias {
        alias: "acpclient",
        software: AgentSoftware::Acp,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    AgentSoftwareAlias {
        alias: "cloudcodex",
        software: AgentSoftware::CloudCodex,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    AgentSoftwareAlias {
        alias: "cloudcopilot",
        software: AgentSoftware::CloudCopilot,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    AgentSoftwareAlias {
        alias: "cloudcursor",
        software: AgentSoftware::CloudCursor,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
    AgentSoftwareAlias {
        alias: "cloudjules",
        software: AgentSoftware::CloudJules,
        match_rule: AgentSoftwareAliasMatch::Normalized,
    },
];

impl std::fmt::Display for AgentSoftware {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.cli_arg())
    }
}

impl std::str::FromStr for AgentSoftware {
    type Err = AgentSoftwareParseError;

    /// Parse an agent software from a string.
    ///
    /// This uses flexible matching: case-insensitive and accepts multiple
    /// common aliases (e.g., "claude", "claude-code", "ClaudeCode" all work).
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_str_flexible(s).ok_or_else(|| AgentSoftwareParseError {
            input: s.to_string(),
        })
    }
}

/// Error type for failed `AgentSoftware` parsing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentSoftwareParseError {
    /// The input string that failed to parse.
    pub input: String,
}

impl std::fmt::Display for AgentSoftwareParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Unknown agent '{}'. Valid agents: {}",
            self.input,
            AgentSoftware::all().iter().map(|a| a.cli_arg()).collect::<Vec<_>>().join(", ")
        )
    }
}

impl std::error::Error for AgentSoftwareParseError {}

impl AgentSoftware {
    /// The keys that interrupt the agent's current turn in its own terminal
    /// and keep it at its prompt ("Esc to interrupt"), which its recorder
    /// types when the session is interrupted (`specs/REST-Service/API.md`
    /// § Interrupt the Current Turn). `None` for an agent whose interrupt is
    /// not known: it is not interrupted rather than sent a guess (Ctrl-C
    /// ends some agents).
    #[must_use]
    pub fn interrupt_keys(&self) -> Option<&'static [u8]> {
        match self {
            Self::Claude | Self::Codex => Some(b"\x1b"),
            _ => None,
        }
    }

    /// Get the CLI argument string for this agent software (lowercase)
    pub fn cli_arg(&self) -> &'static str {
        match self {
            AgentSoftware::Codex => "codex",
            AgentSoftware::Claude => "claude",
            AgentSoftware::Copilot => "copilot",
            AgentSoftware::Gemini => "gemini",
            AgentSoftware::Opencode => "opencode",
            AgentSoftware::Qwen => "qwen",
            AgentSoftware::CursorCli => "cursor-cli",
            AgentSoftware::Cursor => "cursor-gui",
            AgentSoftware::Goose => "goose",
            AgentSoftware::Grok => "grok",
            AgentSoftware::Amp => "amp",
            AgentSoftware::Muse => "muse",
            AgentSoftware::Zcode => "zcode",
            AgentSoftware::MinimaxCode => "minimax-code",
            AgentSoftware::AntiGravity => "agy",
            AgentSoftware::Antigravity => "antigravity",
            AgentSoftware::Acp => "acp",
            AgentSoftware::CloudCodex => "cloud-codex",
            AgentSoftware::CloudCopilot => "cloud-copilot",
            AgentSoftware::CloudCursor => "cloud-cursor",
            AgentSoftware::CloudJules => "cloud-jules",
        }
    }

    /// Check if this agent software supports credential acquisition.
    ///
    /// Only certain agents have credential acquisition flows implemented.
    /// This is used by the credentials subsystem to validate agent types.
    /// Amp accounts are storable since HL6 of the Host-Home Launch
    /// Composition milestones: a launch projects them as `AMP_API_KEY`,
    /// although Agent Harbor has no login flow for Amp.
    pub fn supports_credentials(&self) -> bool {
        Self::credential_capable_variants().contains(self)
    }

    /// Get all agent software variants that support credential acquisition.
    pub fn credential_capable_variants() -> &'static [AgentSoftware] {
        &[
            AgentSoftware::Codex,
            AgentSoftware::Claude,
            AgentSoftware::CursorCli,
            AgentSoftware::Cursor,
            AgentSoftware::Gemini,
            AgentSoftware::Grok,
            AgentSoftware::AntiGravity,
            AgentSoftware::Opencode,
            AgentSoftware::Amp,
            // G9 (`specs/Remote-LLM-Proxy-Goose-Qwen-Copilot.md`): API-key
            // accounts of Goose and Qwen Code, and GitHub tokens of Copilot
            // CLI, which `ah credentials add` / `import` store.
            AgentSoftware::Goose,
            AgentSoftware::Qwen,
            AgentSoftware::Copilot,
            // SAC-M15 (`specs/Credential-Automation.md` CRED-AREQ14): a Meta
            // API key (`add`) or Muse's Meta-account login (`import`), which
            // `ah muse` projects into its launch home's file backend.
            AgentSoftware::Muse,
        ]
    }

    /// Get the binary name for launching this agent in ACP mode.
    ///
    /// Returns the executable name to spawn for this agent type.
    pub fn acp_binary_name(&self) -> &'static str {
        match self {
            AgentSoftware::Codex => "codex-acp",
            AgentSoftware::Claude => "claude-code-acp",
            AgentSoftware::Copilot => "copilot", // Placeholder - no ACP support yet
            AgentSoftware::Gemini => "gemini",   // Placeholder - no ACP support yet
            AgentSoftware::Opencode => "opencode-local",
            AgentSoftware::Qwen => "qwen", // Placeholder - no ACP support yet
            AgentSoftware::CursorCli => "cursor-cli",
            AgentSoftware::Cursor => "cursor-gui",
            AgentSoftware::Goose => "goose",
            AgentSoftware::Grok => "grok",
            AgentSoftware::Amp => "amp",           // Amp CLI binary
            AgentSoftware::Muse => "muse",         // No ACP mode; see supports_acp().
            AgentSoftware::Zcode => "zcode",       // No ACP mode; see supports_acp().
            AgentSoftware::MinimaxCode => "mcode", // `mcode acp`
            AgentSoftware::AntiGravity => "agy",   // AntiGravity CLI binary
            AgentSoftware::Antigravity => "antigravity",
            AgentSoftware::Acp => "acp-client", // Generic ACP client
            AgentSoftware::CloudCodex => "cloud-codex-adapter",
            AgentSoftware::CloudCopilot => "cloud-copilot-adapter",
            AgentSoftware::CloudCursor => "cloud-cursor-adapter",
            AgentSoftware::CloudJules => "cloud-jules-adapter",
        }
    }

    /// Get the ACP-specific command line arguments for this agent.
    ///
    /// Returns arguments to pass when spawning the agent in ACP mode.
    pub fn acp_args(&self) -> &'static [&'static str] {
        match self {
            AgentSoftware::Opencode => &["acp"],
            AgentSoftware::Goose => &["acp"],
            AgentSoftware::Grok => &["agent", "stdio"],
            AgentSoftware::Codex => &[], // codex-acp launches directly in ACP mode
            AgentSoftware::Claude => &[], // claude-code-acp launches directly in ACP mode
            AgentSoftware::Copilot => &[], // Placeholder
            AgentSoftware::Gemini => &[], // Placeholder
            AgentSoftware::Qwen => &[],  // Placeholder
            AgentSoftware::CursorCli => &[], // Placeholder
            AgentSoftware::Cursor => &[], // Placeholder
            AgentSoftware::Amp => &[],   // Amp uses --execute for non-interactive mode
            // Muse has no ACP endpoint (MSP over `muse serve` instead).
            AgentSoftware::Muse => &[],
            // ZCode removed its `acp` command; `app-server` is its own RPC.
            AgentSoftware::Zcode => &[],
            // MiniMax Code serves ACP over stdio (`mcode acp`).
            AgentSoftware::MinimaxCode => &["acp"],
            // agy has no ACP mode; see supports_acp().
            AgentSoftware::AntiGravity => &[],
            AgentSoftware::Antigravity => &[],
            AgentSoftware::Acp => &["stdio"],   // Generic ACP mode
            AgentSoftware::CloudCodex => &[],   // Cloud adapters launch directly in ACP mode
            AgentSoftware::CloudCopilot => &[], // Cloud adapters launch directly in ACP mode
            AgentSoftware::CloudCursor => &[],  // Cloud adapters launch directly in ACP mode
            AgentSoftware::CloudJules => &[],   // Cloud adapters launch directly in ACP mode
        }
    }

    /// Check if this agent has a direct CLI launcher command (`ah codex`, `ah claude`, etc.).
    ///
    /// Agents with direct launchers can be invoked as `ah <agent>` instead of
    /// `ah agent start --agent <agent>`. Internal agent types (mock, acp, cloud-*)
    /// do not have launchers.
    pub fn has_direct_launcher(&self) -> bool {
        // The task executor and the REST server launch a direct-launcher
        // agent as `ah <cli_arg>`, so an agent belongs here only once that
        // subcommand exists (Muse joined with `ah muse`, Muse campaign M4;
        // ZCode with `ah zcode`, ZCode campaign M6).
        matches!(
            self,
            AgentSoftware::Codex
                | AgentSoftware::Claude
                | AgentSoftware::Copilot
                | AgentSoftware::Gemini
                | AgentSoftware::Goose
                | AgentSoftware::Grok
                | AgentSoftware::Muse
                | AgentSoftware::Zcode
                | AgentSoftware::MinimaxCode
                | AgentSoftware::Amp
                | AgentSoftware::CursorCli
                | AgentSoftware::Cursor
                | AgentSoftware::Opencode
                | AgentSoftware::Qwen
                | AgentSoftware::AntiGravity
                | AgentSoftware::Antigravity
        )
    }

    /// Whether this agent's launcher maps a per-task tool allow-list
    /// (`CreateTaskRequest::allowedTools`, `ah agent start --allowed-tools`)
    /// onto the agent CLI's own allow-list and stops bypassing its permission
    /// prompts (`specs/REST-Service/API.md` § "Per-task tool allow-list").
    ///
    /// An agent belongs here only once its launcher enforces the list. Every
    /// other agent REFUSES a launch that carries one, at task creation and in
    /// `ah agent start`: running it with its full tool set while the caller
    /// believed it bounded would be the silent widening the field exists to
    /// prevent.
    pub fn supports_tool_allow_list(&self) -> bool {
        matches!(self, AgentSoftware::Claude)
    }

    /// Check if this agent has native ACP (Agent Client Protocol) support.
    ///
    /// Muse is absent on purpose: it has no ACP endpoint (its structured
    /// surface is MSP over `muse serve`); an MSP→ACP bridge is a separate,
    /// optional decision (Muse campaign M13). ZCode is absent too: upstream
    /// removed its `acp` command (`Unknown command: acp`), and `app-server`
    /// speaks ZCode's own RPC protocol, not ACP.
    pub fn supports_acp(&self) -> bool {
        matches!(
            self,
            AgentSoftware::Codex
                | AgentSoftware::Claude
                | AgentSoftware::Opencode
                | AgentSoftware::Goose
                | AgentSoftware::Grok
                | AgentSoftware::MinimaxCode
                | AgentSoftware::CloudCodex
                | AgentSoftware::CloudCopilot
                | AgentSoftware::CloudCursor
                | AgentSoftware::CloudJules
        )
    }

    /// Whether this agent's CLI can **append** to its built-in system prompt.
    ///
    /// `specs/Configuration.md` § "System Prompt Modes & Delivery Channels"
    /// calls this `Capability::AppendSystemPrompt` and names the flag
    /// (`--append-system-prompt <file|text>`); it is what the `lite` mode
    /// needs, and what `auto` prefers. An agent that answers `false` here is
    /// not unusable with `--role` — the spec's universal `assembly` fallback
    /// still applies — but it cannot carry a role prompt into a session that
    /// runs **no initial turn**, because assembly has no turn to prepend to.
    ///
    /// Conservative by construction: an agent is listed only once its adapter
    /// actually passes the flag, because claiming the capability without
    /// passing it is exactly the "parsed, printed and never delivered" failure
    /// the role flag exists to avoid.
    pub fn supports_append_system_prompt(&self) -> bool {
        matches!(self, AgentSoftware::Claude)
    }

    /// Whether this agent's CLI can **replace** its system prompt, the
    /// `Capability::ReplaceSystemPrompt` of the same specification table
    /// (`--system-prompt <file|text>`), which the `full` mode needs.
    pub fn supports_replace_system_prompt(&self) -> bool {
        matches!(self, AgentSoftware::Claude)
    }

    /// Get the agent type identifier for the LLM API Proxy.
    ///
    /// The proxy uses this to understand which agent it's serving and adjust
    /// its behavior accordingly (e.g., scenario format expectations).
    pub fn proxy_agent_type(&self) -> &'static str {
        match self {
            AgentSoftware::Codex => "codex",
            AgentSoftware::Claude => "claude",
            AgentSoftware::Copilot => "copilot",
            AgentSoftware::Gemini => "gemini",
            AgentSoftware::Opencode => "opencode",
            AgentSoftware::Qwen => "qwen",
            AgentSoftware::CursorCli => "cursor-cli",
            AgentSoftware::Cursor => "cursor-gui",
            AgentSoftware::Goose => "goose",
            AgentSoftware::Grok => "grok",
            AgentSoftware::Amp => "amp",
            AgentSoftware::Muse => "muse",
            AgentSoftware::Zcode => "zcode",
            AgentSoftware::MinimaxCode => "minimax-code",
            AgentSoftware::AntiGravity => "agy",
            AgentSoftware::Antigravity => "antigravity",
            AgentSoftware::Acp => "acp",
            AgentSoftware::CloudCodex => "cloud-codex",
            AgentSoftware::CloudCopilot => "cloud-copilot",
            AgentSoftware::CloudCursor => "cloud-cursor",
            AgentSoftware::CloudJules => "cloud-jules",
        }
    }

    /// Convert the ACP launch command to a shell-style command string.
    ///
    /// Returns a string like "opencode-local acp" or "claude-code-acp".
    pub fn to_acp_command_string(&self) -> String {
        let args = self.acp_args();
        if args.is_empty() {
            self.acp_binary_name().to_string()
        } else {
            format!("{} {}", self.acp_binary_name(), args.join(" "))
        }
    }

    /// Get a human-readable display name for this agent software.
    pub fn display_name(&self) -> &'static str {
        match self {
            AgentSoftware::Codex => "Codex",
            AgentSoftware::Claude => "Claude Code",
            AgentSoftware::Copilot => "GitHub Copilot",
            AgentSoftware::Gemini => "Gemini",
            AgentSoftware::Opencode => "OpenCode",
            AgentSoftware::Qwen => "Qwen",
            AgentSoftware::CursorCli => "Cursor CLI",
            AgentSoftware::Cursor => "Cursor GUI",
            AgentSoftware::Goose => "Goose",
            AgentSoftware::Grok => "Grok Build",
            AgentSoftware::Amp => "Amp Code",
            AgentSoftware::Muse => "Muse Code",
            AgentSoftware::Zcode => "ZCode (Z.ai)",
            AgentSoftware::MinimaxCode => "MiniMax Code",
            AgentSoftware::AntiGravity => "AntiGravity CLI",
            AgentSoftware::Antigravity => "Antigravity",
            AgentSoftware::Acp => "ACP Client",
            AgentSoftware::CloudCodex => "Cloud Codex",
            AgentSoftware::CloudCopilot => "Cloud Copilot",
            AgentSoftware::CloudCursor => "Cloud Cursor",
            AgentSoftware::CloudJules => "Cloud Jules",
        }
    }

    /// Get a concise display name for compact UI chrome, such as the
    /// session-viewer footer switch affordance ("Switch to <name> TUI").
    ///
    /// This is a safe superset of [`Self::display_name`]: only the Claude
    /// agent shortens ("Claude Code" -> "Claude") so the label plus the
    /// trailing footer status both fit; every other variant delegates to
    /// [`Self::display_name`] and stays identical.
    pub fn short_display_name(&self) -> &'static str {
        match self {
            AgentSoftware::Claude => "Claude",
            AgentSoftware::Codex
            | AgentSoftware::Copilot
            | AgentSoftware::Gemini
            | AgentSoftware::Opencode
            | AgentSoftware::Qwen
            | AgentSoftware::CursorCli
            | AgentSoftware::Cursor
            | AgentSoftware::Goose
            | AgentSoftware::Grok
            | AgentSoftware::Amp
            | AgentSoftware::Muse
            | AgentSoftware::Zcode
            | AgentSoftware::MinimaxCode
            | AgentSoftware::AntiGravity
            | AgentSoftware::Antigravity
            | AgentSoftware::Acp
            | AgentSoftware::CloudCodex
            | AgentSoftware::CloudCopilot
            | AgentSoftware::CloudCursor
            | AgentSoftware::CloudJules => self.display_name(),
        }
    }

    /// Parse an agent software from a string with flexible matching.
    ///
    /// Accepts various formats like "claude", "claude-code", "ClaudeCode", etc.
    pub fn from_str_flexible(s: &str) -> Option<Self> {
        if let Some(entry) = AGENT_SOFTWARE_ALIASES.iter().find(|entry| {
            entry.match_rule == AgentSoftwareAliasMatch::Exact
                && entry.alias.eq_ignore_ascii_case(s)
        }) {
            return Some(entry.software);
        }
        let normalized = s.to_lowercase().replace(['-', '_'], "");
        AGENT_SOFTWARE_ALIASES
            .iter()
            .find(|entry| {
                entry.match_rule == AgentSoftwareAliasMatch::Normalized && entry.alias == normalized
            })
            .map(|entry| entry.software)
    }

    /// Return the single executable alias inventory used by flexible parsing.
    pub fn canonical_aliases() -> &'static [AgentSoftwareAlias] {
        AGENT_SOFTWARE_ALIASES
    }

    /// Parse the spelling a **configuration file** may use for an agent.
    ///
    /// `specs/Configuration.md` §Keys (`default-agents`) and
    /// `specs/TUI-PRD.md` §Configuration both spell the key's `software` field
    /// the way the command line does — `software = "claude"` — while
    /// [`AgentSoftware`]'s derived `Deserialize` accepts only the exact variant
    /// name (`"Claude"`), which is the REST wire format. This is the one
    /// function that reads both, so a configuration file and a wire payload do
    /// not need two readers.
    ///
    /// **The exact variant name is tried first, and that order is
    /// load-bearing rather than cosmetic.** [`AgentSoftware::Cursor`]
    /// serializes as `"Cursor"`, whose *normalized* spelling
    /// [`Self::from_str_flexible`] maps to [`AgentSoftware::CursorCli`] — a
    /// different agent — and `AntiGravity`/`Antigravity` collide the same way.
    /// Consulting the alias registry first would silently rewrite those two
    /// variants on every round trip through a configuration document.
    pub fn from_config_spelling(spelling: &str) -> Option<Self> {
        if let Ok(exact) =
            serde_json::from_value::<Self>(serde_json::Value::String(spelling.to_string()))
        {
            return Some(exact);
        }
        Self::from_str_flexible(spelling)
    }

    /// The configuration id of the upstream LLM provider an account of this
    /// agent software reaches (`ah_config_types::llm_policy::UpstreamLlmProvider::id`:
    /// `anthropic`, `openai`, …), or `None` for agent software that can reach
    /// several providers (OpenCode, Goose, ACP, Qwen, Amp).
    ///
    /// The one table behind both the launch-time routing resolver
    /// (`ah_credentials::routing::provider_for_agent`) and the session's
    /// data-source governance (`crate::DataSourceGovernance::permits`), so an
    /// `<agent>:<label>` account token means the same account in both.
    pub const fn upstream_provider_id(&self) -> Option<&'static str> {
        match self {
            AgentSoftware::Claude => Some("anthropic"),
            AgentSoftware::Codex | AgentSoftware::CloudCodex => Some("openai"),
            AgentSoftware::Gemini
            | AgentSoftware::AntiGravity
            | AgentSoftware::Antigravity
            | AgentSoftware::CloudJules => Some("google"),
            AgentSoftware::Grok => Some("xai"),
            AgentSoftware::Cursor | AgentSoftware::CursorCli | AgentSoftware::CloudCursor => {
                Some("cursor")
            }
            AgentSoftware::Copilot | AgentSoftware::CloudCopilot => Some("github"),
            AgentSoftware::Opencode
            | AgentSoftware::Goose
            | AgentSoftware::Acp
            | AgentSoftware::Qwen
            | AgentSoftware::Amp => None,
            // Meta is not modelled as an upstream provider until the Muse
            // campaign's M10 (credentials parity), so a Muse account satisfies
            // no provider restriction.
            AgentSoftware::Muse => None,
            // Z.ai is not modelled as an upstream provider until the ZCode
            // campaign's M18 (credentials parity); until then a ZCode account
            // satisfies no provider restriction.
            AgentSoftware::Zcode => None,
            // MiniMax is not modelled as an upstream LLM provider until the
            // MiniMax Code campaign's M18 (credentials parity); until then a
            // MiniMax Code account satisfies no provider restriction.
            AgentSoftware::MinimaxCode => None,
        }
    }

    /// Get all available agent software variants.
    pub fn all() -> &'static [AgentSoftware] {
        &[
            AgentSoftware::Codex,
            AgentSoftware::Claude,
            AgentSoftware::Copilot,
            AgentSoftware::Gemini,
            AgentSoftware::Opencode,
            AgentSoftware::Qwen,
            AgentSoftware::CursorCli,
            AgentSoftware::Cursor,
            AgentSoftware::Goose,
            AgentSoftware::Grok,
            AgentSoftware::Amp,
            AgentSoftware::Muse,
            AgentSoftware::Zcode,
            AgentSoftware::MinimaxCode,
            AgentSoftware::AntiGravity,
            AgentSoftware::Antigravity,
            AgentSoftware::Acp,
            AgentSoftware::CloudCodex,
            AgentSoftware::CloudCopilot,
            AgentSoftware::CloudCursor,
            AgentSoftware::CloudJules,
        ]
    }

    /// Whether this agent supports session resume (loading previous conversation).
    ///
    /// Deprecated: this hand-written list disagrees with the recovery
    /// capability registry (it omits Gemini, Qwen, Copilot and Cursor CLI,
    /// which the registry resumes). Ask the registry instead:
    /// `ah_recovery_capability::registry().native_resume(software).is_ok()`,
    /// or `.seeded_resume(software)` when Agent Harbor also writes the session
    /// it resumes (`specs/Agent-Session-Supervision.md` §6). The value is kept
    /// unchanged for compatibility; no production code calls it, which
    /// `ah-cli`'s `session_supervision_registry_single_source` scan enforces.
    #[deprecated(
        note = "a hand-written list that drifts from the recovery capability registry; use \
                `ah_recovery_capability::registry().native_resume(software).is_ok()` \
                (or `.seeded_resume(software)`)"
    )]
    pub fn supports_resume(&self) -> bool {
        // Muse resumes by session id (`muse resume <ref>`, `muse exec
        // --session-id <uuid>`), verified with its offline echo provider.
        matches!(
            self,
            Self::Claude
                | Self::Codex
                | Self::Opencode
                | Self::Goose
                | Self::Grok
                | Self::Muse
                | Self::AntiGravity
        )
    }

    /// Whether this agent supports sub-agent spawning (e.g., Claude Code's Task tool)
    pub fn supports_sub_agents(&self) -> bool {
        matches!(
            self,
            Self::Claude | Self::Codex | Self::Opencode | Self::Goose | Self::AntiGravity
        )
    }

    /// Behavior when resuming a session interrupted during sub-agent execution.
    ///
    /// When a session is truncated mid-sub-agent (tool_use dispatched but no tool_result),
    /// agents handle the dangling tool call differently:
    ///
    /// - `DropDanglingCall`: Agent silently drops the dangling tool_use and resumes
    ///   as the parent agent. Claude Code v2.1.77 drops silently; Goose v1.23.2
    ///   uses `fix_tool_calling()` to remove orphaned requests with logging.
    /// - `SynthesizeAbortedResult`: Agent auto-generates an error result for the
    ///   dangling call. Codex v0.118.0 uses `ensure_call_outputs_present()` to
    ///   create "aborted" outputs before sending to the API; ZCode 0.18.0's
    ///   session-history hydrator answers a tool part left pending or running
    ///   with `[Tool execution was interrupted before resume]`.
    /// - `SessionCorrupts`: Agent includes the dangling tool_use as-is and the API
    ///   rejects it with 400, making the session permanently broken. OpenCode v1.2.27
    ///   has this bug (anomalyco/opencode#21326).
    ///
    /// Version notes (last verified Apr 30, 2026):
    /// - Claude Code 2.1.77: tested via diagnostic E2E (real binary + mock LLM)
    /// - Codex 0.118.0: source analysis of `normalize.rs` in codex-rs
    /// - Goose 1.23.2: source analysis of `conversation/mod.rs` (fix_tool_calling)
    /// - OpenCode 1.2.27: confirmed via upstream GitHub issue #21326
    /// - ZCode 0.18.0 (tag v4.0.0): source analysis of
    ///   `packages/core/src/agent/session-history-hydrator.ts`
    ///
    /// For AHR → session file conversion, always synthesize error results for dangling
    /// tool calls to ensure compatibility with all agents.
    pub fn interrupted_subagent_resume_behavior(&self) -> InterruptedSubAgentResumeBehavior {
        match self {
            Self::Claude | Self::Goose | Self::AntiGravity => {
                InterruptedSubAgentResumeBehavior::DropDanglingCall
            }
            Self::Codex | Self::Zcode => InterruptedSubAgentResumeBehavior::SynthesizeAbortedResult,
            Self::Opencode => InterruptedSubAgentResumeBehavior::SessionCorrupts,
            _ => InterruptedSubAgentResumeBehavior::NotApplicable,
        }
    }

    /// Whether this agent has a session writer for generating native session files.
    ///
    /// Deprecated: this hand-written list disagrees with the production
    /// writers (it omits Gemini and Qwen). Ask the production writer registry,
    /// `ah_agents::session_writer_registry::has_production_session_writer(&agent_type)`,
    /// or the recovery capability registry's AHR import declaration,
    /// `ah_recovery_capability::registry().seeded_resume(software).is_ok()`
    /// (`specs/Agent-Session-Supervision.md` §7.3). The value is kept
    /// unchanged for compatibility; no production code calls it, which
    /// `ah-cli`'s `session_supervision_registry_single_source` scan enforces.
    #[deprecated(
        note = "a hand-written list that drifts from the production session writers; use \
                `ah_agents::session_writer_registry::has_production_session_writer` or \
                `ah_recovery_capability::registry().seeded_resume(software)`"
    )]
    pub fn has_session_writer(&self) -> bool {
        matches!(
            self,
            Self::Claude
                | Self::Codex
                | Self::Opencode
                | Self::Goose
                | Self::Grok
                | Self::AntiGravity
        )
    }

    /// Whether this agent has a session watcher for parsing native session files
    /// Whether this agent has native hook-based snapshot support.
    ///
    /// Agents with hooks (PostToolUse, plugins) provide precise snapshot timing
    /// — one snapshot per tool use, triggered at the right moment. When hooks
    /// are available, shim-triggered snapshots should be suppressed to avoid
    /// duplicates and spurious snapshots from non-tool processes.
    pub fn has_snapshot_hooks(&self) -> bool {
        matches!(self, Self::Claude | Self::Opencode)
    }

    pub fn has_session_watcher(&self) -> bool {
        matches!(
            self,
            Self::Claude | Self::Codex | Self::Opencode | Self::Goose | Self::AntiGravity
        )
    }

    /// Runtime credential switching capability for this agent family.
    ///
    /// This is intentionally version-sensitive. The values capture the latest
    /// Agent Harbor transparent-fault evidence and source review, and must be
    /// revalidated whenever a supported third-party agent version changes.
    pub fn credential_switching_capability(&self) -> CredentialSwitchingCapability {
        match self {
            Self::Claude => CredentialSwitchingCapability {
                preferred_strategy: CredentialSwitchStrategy::DynamicCredentialHelper,
                subscription_strategy: CredentialSwitchStrategy::DynamicCredentialHelper,
                fallback_strategy: Some(CredentialSwitchStrategy::ProxySideAuth),
                proxy_auth_scheme: ProxyCredentialAuthScheme::AnthropicApiKeyOrOAuthBearer,
                billing_model: CredentialBillingModel::SubscriptionPreferred,
                subscription_protocol:
                    SubscriptionCredentialProtocol::VerifiedClaudeCodeOAuthBearer,
                reload_behavior: CredentialReloadBehavior::DynamicAfterOneStaleRetry,
                source_available: false,
                requires_fixed_version_impersonation: false,
                verified_version: "Claude Code 2.1.137",
                last_verified: "2026-05-20",
            },
            Self::Codex => CredentialSwitchingCapability {
                preferred_strategy: CredentialSwitchStrategy::ProxySideAuth,
                subscription_strategy: CredentialSwitchStrategy::ProxySideAuth,
                fallback_strategy: None,
                proxy_auth_scheme: ProxyCredentialAuthScheme::OpenAiCompatibleBearer,
                billing_model: CredentialBillingModel::SubscriptionPreferred,
                subscription_protocol: SubscriptionCredentialProtocol::VerifiedCodexChatGptBackend,
                reload_behavior: CredentialReloadBehavior::CachedForProcess,
                source_available: true,
                requires_fixed_version_impersonation: false,
                verified_version: "Codex CLI 0.130.0",
                last_verified: "2026-05-20",
            },
            Self::Qwen => CredentialSwitchingCapability {
                preferred_strategy: CredentialSwitchStrategy::ProxySideAuth,
                subscription_strategy: CredentialSwitchStrategy::FailClosed,
                fallback_strategy: None,
                proxy_auth_scheme: ProxyCredentialAuthScheme::OpenAiCompatibleBearer,
                billing_model: CredentialBillingModel::MeteredApiKey,
                subscription_protocol: SubscriptionCredentialProtocol::NotApplicable,
                reload_behavior: CredentialReloadBehavior::CachedForProcess,
                source_available: true,
                requires_fixed_version_impersonation: false,
                verified_version: "Qwen Code 0.15.6",
                last_verified: "2026-05-20",
            },
            Self::Opencode | Self::Goose | Self::Grok => CredentialSwitchingCapability {
                preferred_strategy: CredentialSwitchStrategy::ProxySideAuth,
                subscription_strategy: CredentialSwitchStrategy::FailClosed,
                fallback_strategy: None,
                proxy_auth_scheme: ProxyCredentialAuthScheme::ProviderNativeApiKey,
                billing_model: CredentialBillingModel::MeteredApiKey,
                subscription_protocol: SubscriptionCredentialProtocol::NotApplicable,
                reload_behavior: CredentialReloadBehavior::CachedForProcess,
                source_available: true,
                requires_fixed_version_impersonation: false,
                verified_version: match self {
                    Self::Opencode => "OpenCode 1.14.35",
                    Self::Goose => "Goose 1.28.0",
                    Self::Grok => "Grok Build 0.2.73",
                    _ => unreachable!(),
                },
                last_verified: "2026-05-20",
            },
            Self::Gemini => CredentialSwitchingCapability {
                preferred_strategy: CredentialSwitchStrategy::ProxySideAuth,
                subscription_strategy: CredentialSwitchStrategy::FailClosed,
                fallback_strategy: None,
                proxy_auth_scheme: ProxyCredentialAuthScheme::GoogleApiKeyHeader,
                billing_model: CredentialBillingModel::MeteredApiKey,
                subscription_protocol:
                    SubscriptionCredentialProtocol::UnverifiedGoogleCodeAssistOAuth,
                reload_behavior: CredentialReloadBehavior::StaticProcessCredential,
                source_available: true,
                requires_fixed_version_impersonation: false,
                verified_version: "Gemini CLI 0.41.2",
                last_verified: "2026-05-20",
            },
            Self::CursorCli => CredentialSwitchingCapability {
                preferred_strategy: CredentialSwitchStrategy::ProxySideAuth,
                subscription_strategy: CredentialSwitchStrategy::ProxySideAuth,
                fallback_strategy: None,
                proxy_auth_scheme: ProxyCredentialAuthScheme::CursorBearer,
                billing_model: CredentialBillingModel::SubscriptionPreferred,
                subscription_protocol: SubscriptionCredentialProtocol::FixedVersionCursorBearer,
                reload_behavior: CredentialReloadBehavior::CachedForProcess,
                source_available: false,
                requires_fixed_version_impersonation: true,
                verified_version: "Cursor Agent 2026.04.08-a41fba1",
                last_verified: "2026-07-13",
            },
            Self::Cursor => CredentialSwitchingCapability {
                preferred_strategy: CredentialSwitchStrategy::ProxySideAuth,
                subscription_strategy: CredentialSwitchStrategy::ProxySideAuth,
                fallback_strategy: None,
                proxy_auth_scheme: ProxyCredentialAuthScheme::CursorBearer,
                billing_model: CredentialBillingModel::SubscriptionPreferred,
                subscription_protocol: SubscriptionCredentialProtocol::FixedVersionCursorBearer,
                reload_behavior: CredentialReloadBehavior::CachedForProcess,
                source_available: false,
                requires_fixed_version_impersonation: true,
                verified_version: "Cursor 3.11.19",
                last_verified: "2026-07-17",
            },
            Self::Copilot => CredentialSwitchingCapability {
                preferred_strategy: CredentialSwitchStrategy::ProxySideAuth,
                subscription_strategy: CredentialSwitchStrategy::ProxySideAuth,
                fallback_strategy: None,
                proxy_auth_scheme: ProxyCredentialAuthScheme::GitHubBearer,
                billing_model: CredentialBillingModel::SubscriptionPreferred,
                subscription_protocol:
                    SubscriptionCredentialProtocol::FixedVersionGitHubCopilotBearer,
                reload_behavior: CredentialReloadBehavior::CachedForProcess,
                source_available: false,
                requires_fixed_version_impersonation: true,
                verified_version: "GitHub Copilot CLI 1.0.40",
                last_verified: "2026-05-20",
            },
            // Muse: no credential path is classified until the campaign's M10.
            // ZCode: unmeasured until the ZCode campaign's M18 runs the
            // credential-switch probe (spec § Credential switching).
            // MiniMax Code: unmeasured until its campaign's M18 likewise.
            Self::Amp | Self::Muse | Self::Zcode | Self::MinimaxCode => {
                CredentialSwitchingCapability {
                    preferred_strategy: CredentialSwitchStrategy::FailClosed,
                    subscription_strategy: CredentialSwitchStrategy::FailClosed,
                    fallback_strategy: None,
                    proxy_auth_scheme: ProxyCredentialAuthScheme::Unknown,
                    billing_model: CredentialBillingModel::Unknown,
                    subscription_protocol: SubscriptionCredentialProtocol::Unknown,
                    reload_behavior: CredentialReloadBehavior::Unknown,
                    source_available: false,
                    requires_fixed_version_impersonation: true,
                    verified_version: "unclassified",
                    last_verified: "2026-05-20",
                }
            }
            Self::AntiGravity | Self::Antigravity => CredentialSwitchingCapability {
                preferred_strategy: CredentialSwitchStrategy::ProxySideAuth,
                subscription_strategy: CredentialSwitchStrategy::FailClosed,
                fallback_strategy: None,
                proxy_auth_scheme: ProxyCredentialAuthScheme::ProviderNativeApiKey,
                billing_model: CredentialBillingModel::MeteredApiKey,
                subscription_protocol: SubscriptionCredentialProtocol::NotApplicable,
                reload_behavior: CredentialReloadBehavior::CachedForProcess,
                source_available: true,
                requires_fixed_version_impersonation: false,
                verified_version: match self {
                    Self::AntiGravity => "AntiGravity CLI 1.0.0",
                    Self::Antigravity => "Antigravity 2.3.0",
                    _ => unreachable!(),
                },
                last_verified: "2026-07-17",
            },

            Self::Acp
            | Self::CloudCodex
            | Self::CloudCopilot
            | Self::CloudCursor
            | Self::CloudJules => CredentialSwitchingCapability {
                preferred_strategy: CredentialSwitchStrategy::FailClosed,
                subscription_strategy: CredentialSwitchStrategy::FailClosed,
                fallback_strategy: None,
                proxy_auth_scheme: ProxyCredentialAuthScheme::Unknown,
                billing_model: CredentialBillingModel::Unknown,
                subscription_protocol: SubscriptionCredentialProtocol::NotApplicable,
                reload_behavior: CredentialReloadBehavior::Unknown,
                source_available: false,
                requires_fixed_version_impersonation: false,
                verified_version: "not applicable",
                last_verified: "2026-05-21",
            },
        }
    }

    /// Version-aware capability facet for the **Extras per-agent translation
    /// layer** (Extras.md §"Per-Agent Translation"): the plugin facet, and the
    /// version the agent's Extensions facets were verified on.
    ///
    /// An Extension's skills and MCP servers are Shared Agent Configuration
    /// concepts, so their support is the Agent Capability Model's
    /// configuration facet (`specs/Agent-Capability-Model.md` § Configuration
    /// Facet, keys `skills` and `mcp-servers`, SAC-AREQ5), read at
    /// `verified_version` by `ah_agents::extensions_translate::extension_piece_support`.
    /// A plugin is Agent Harbor's own concept (an Extension's `[[plugins]]`),
    /// so its facet stays here, following the honest-unknown discipline of
    /// the [Agent-Capability-Model](../../../specs/Agent-Capability-Model.md):
    ///
    /// - [`ExtensionPieceSupport::Supported`] names the concrete surface the piece
    ///   materializes to (e.g. Goose `--with-extension`).
    /// - [`ExtensionPieceSupport::Unsupported`] is a hard "the agent cannot host
    ///   this piece" (e.g. the cloud browser-automation adapters and the
    ///   generic ACP bridge have no local materialization surface at all).
    /// - [`ExtensionPieceSupport::Unverified`] means the translator has not yet
    ///   confirmed a surface for this agent/version; the feasibility gate
    ///   surfaces it honestly rather than pretending the piece is active.
    ///
    /// This mirrors the [`credential_switching_capability`] precedent: it is
    /// intentionally version-sensitive and carries the `verified_version` the
    /// facets were validated against, so a translation diagnostic can name the
    /// exact agent build it applies to.
    ///
    /// [`credential_switching_capability`]: AgentSoftware::credential_switching_capability
    pub fn extra_translation_capability(&self) -> ExtensionTranslationCapability {
        // The skill and MCP facets that used to be here are the
        // configuration facet's `skills` and `mcp-servers` records since
        // SAC-M10; the comments below still explain the agents' surfaces.
        // A facet is `Supported` only when both hold: the agent's documented
        // (or locally measured) native surface for the piece, per the
        // configuration survey of 2026-12-04
        // (`docs/research/Agent-Configuration-Survey-2026-12/`), and an Agent
        // Harbor delivery to it — a translator materializer
        // (`ah_agents::extensions_translate`) or the launcher's own skill /
        // MCP handling of `AgentLaunchConfig`. A surface the agent has but
        // Agent Harbor does not deliver to is `Unverified`, never
        // `Unsupported`; `Unsupported` is only "the agent cannot host it".
        // `ah_agents` test `sac_m0_capability_facets_match_survey` pins this
        // table to the survey row by row.
        match self {
            Self::Claude => ExtensionTranslationCapability {
                plugins: ExtensionPieceSupport::Unverified,
                verified_version: "Claude Code 2.1.137",
                last_verified: "2026-07-13",
            },
            // Codex documents repo `.agents/skills` (cwd up to the project
            // root) and user `$HOME/.agents/skills`
            // (<https://learn.chatgpt.com/docs/build-skills>, checked
            // 2026-12-04), so the translator writes `.agents/skills` under its
            // root, which is valid at both scopes. The launcher also writes the
            // session `$CODEX_HOME/skills`, the deprecated user location Codex
            // still reads (`codex-rs/ext/skills/src/host_roots.rs`).
            Self::Codex => ExtensionTranslationCapability {
                // Codex has no plugin/extension install surface ("—" in the
                // Extras.md table).
                plugins: ExtensionPieceSupport::Unsupported,
                verified_version: "Codex CLI 0.167.1",
                last_verified: "2026-12-04",
            },
            Self::CursorCli => ExtensionTranslationCapability {
                plugins: ExtensionPieceSupport::Unverified,
                verified_version: "Cursor Agent 2026.04.08-a41fba1",
                last_verified: "2026-07-13",
            },
            Self::Cursor => ExtensionTranslationCapability {
                plugins: ExtensionPieceSupport::Unverified,
                verified_version: "Cursor 3.11.19",
                last_verified: "2026-07-17",
            },
            Self::Goose => ExtensionTranslationCapability {
                // Goose reads skills from `~/.agents/skills`, `.agents/skills`
                // and `.goose/skills` (survey, goose `documentation/docs/guides`,
                // checked 2026-12-04), but Agent Harbor writes none for it yet.
                plugins: ExtensionPieceSupport::Supported {
                    native_surface: "goose --with-extension",
                },
                verified_version: "Goose 1.28.0",
                last_verified: "2026-12-04",
            },
            // Gemini CLI reads `.agents/skills` (workspace) and
            // `~/.agents/skills` (user) beside its own `.gemini/skills`
            // (<https://geminicli.com/docs/cli/skills>; installed 0.68.0
            // `Storage.getUserAgentSkillsDir()`), and its launcher writes MCP
            // servers into the session `settings.json` `mcpServers`.
            Self::Gemini => ExtensionTranslationCapability {
                plugins: ExtensionPieceSupport::Unverified,
                verified_version: "Gemini CLI 0.68.0",
                last_verified: "2026-12-04",
            },
            // Copilot CLI reads project `.github/skills`, `.agents/skills`,
            // `.claude/skills` and personal `~/.copilot/skills`,
            // `~/.agents/skills` (customization cheat sheet, checked
            // 2026-12-04). Its MCP launch flag was not confirmed against the
            // current command reference, so MCP stays unverified.
            Self::Copilot => ExtensionTranslationCapability {
                plugins: ExtensionPieceSupport::Unverified,
                verified_version: "GitHub Copilot CLI (docs 2026-12-04)",
                last_verified: "2026-12-04",
            },
            // Amp reads `.agents/skills` and `~/.agents/skills`
            // (<https://ampcode.com/docs/customize/skills>) and takes MCP
            // servers with `--mcp-config` (local `amp --help`, checked
            // 2026-12-04).
            Self::Amp => ExtensionTranslationCapability {
                plugins: ExtensionPieceSupport::Unverified,
                verified_version: "Amp 0.0.1794369644",
                last_verified: "2026-12-04",
            },
            // Muse accepts one `-c mcpServers.<name>=…` per server and starts
            // it (measured, `specs/3rd-Party-Agents/Muse.md`); no skill writer.
            Self::Muse => ExtensionTranslationCapability {
                plugins: ExtensionPieceSupport::Unverified,
                verified_version: "Muse Code 1.4.15",
                last_verified: "2026-12-04",
            },
            // Native-launcher agents Agent Harbor delivers neither piece to
            // (or, for ZCode and MiniMax Code, delivers MCP only into an
            // isolated home and refuses a host-home launch, which the facet
            // cannot express until it gains `partial`): honest-unknown.
            Self::Opencode
            | Self::Qwen
            | Self::Grok
            | Self::Zcode
            | Self::MinimaxCode
            | AgentSoftware::AntiGravity => ExtensionTranslationCapability {
                plugins: ExtensionPieceSupport::Unverified,
                verified_version: "unverified",
                last_verified: "2026-12-04",
            },
            // Antigravity reads `.agents/skills` and `~/.gemini/config/skills`
            // (<https://antigravity.google/docs/skills>, checked 2026-12-04):
            // the agent can host skills, Agent Harbor writes none yet.
            AgentSoftware::Antigravity => ExtensionTranslationCapability {
                plugins: ExtensionPieceSupport::Unsupported,
                verified_version: "Antigravity 2.2.1",
                last_verified: "2026-07-17",
            },
            // The generic ACP bridge and cloud browser-automation adapters have
            // no local materialization surface: a piece cannot be hosted here.
            Self::Acp
            | Self::CloudCodex
            | Self::CloudCopilot
            | Self::CloudCursor
            | Self::CloudJules => ExtensionTranslationCapability {
                plugins: ExtensionPieceSupport::Unsupported,
                verified_version: "not applicable",
                last_verified: "2026-07-13",
            },
        }
    }

    /// The Extras-translation plugin/extension facet for this agent.
    pub fn supports_plugins(&self) -> ExtensionPieceSupport {
        self.extra_translation_capability().plugins
    }

    /// The provider/subscription model this agent ships with.
    ///
    /// Most agents bundle their OWN hosted LLM provider/subscription — a fixed
    /// production host Agent Harbor targets via connect-redirect (claude →
    /// `api.anthropic.com`, codex → `api.openai.com`, grok → `api.x.ai`, …).
    /// This is the single source of truth for "which provider host(s) to
    /// connect-redirect", replacing the ad-hoc per-agent host maps that were
    /// duplicated in the request-capture matrix and the production launcher.
    ///
    /// A few agents have NO hosted vendor subscription of their own —
    /// bring-your-own-endpoint clients (e.g. Charmbracelet's **Crush**, which
    /// dials whatever provider endpoint the user configures and sends nothing to
    /// a vendor host), the generic ACP bridge, and the cloud browser-automation
    /// adapters whose provider auth happens in the browser. For those,
    /// `BringYourOwnEndpoint` means no provider connect-redirect applies, and
    /// test-matrix cells must skip provider-redirect setup entirely.
    ///
    /// Each host carries a [`ProviderHostScope`] so both the production launcher
    /// (which redirects only the `Production` hosts it actively targets) and the
    /// hermetic test matrix (which redirects the full superset so an un-gated
    /// cell can never escape to a real provider) derive from ONE table without
    /// changing behavior.
    pub fn provider_model(&self) -> ProviderModel {
        // Ordered host tables. Order is load-bearing: it must match the legacy
        // per-agent route order in `ah_cli::agent_launchers::request_capture_default_routes`
        // and the request-capture matrix's `capture_route_hosts`.
        use ProviderHostScope::{HermeticTestOnly as TestOnly, Production as Prod};

        const CLAUDE: &[ProviderHost] = &[ProviderHost::new("api.anthropic.com", Prod)];
        // CloudCodex drives the same OpenAI provider hosts as Codex.
        const CODEX: &[ProviderHost] = &[
            ProviderHost::new("api.openai.com", Prod),
            ProviderHost::new("chatgpt.com", Prod),
        ];
        const CURSOR: &[ProviderHost] = &[ProviderHost::new("api2.cursor.sh", Prod)];
        const GEMINI: &[ProviderHost] = &[
            ProviderHost::new("cloudcode-pa.googleapis.com", Prod),
            ProviderHost::new("generativelanguage.googleapis.com", Prod),
        ];
        // OpenCode's gateway (Zen `/zen/v1`, Go `/zen/go/v1`), the provider
        // APIs its API keys reach, and the inference hosts of its
        // subscription logins (`specs/3rd-Party-Agents/OpenCode.md`
        // § Credentials): the ChatGPT login's Codex backend, the SuperGrok
        // login's xAI API (not grok CLI's chat proxy) and the Copilot login's
        // API. In remote mode `api.githubcopilot.com` is session-scoped
        // ([`REMOTE_PROXY_SESSION_SCOPED_HOSTS`]).
        const OPENCODE: &[ProviderHost] = &[
            ProviderHost::new("opencode.ai", Prod),
            ProviderHost::new("api.openai.com", Prod),
            ProviderHost::new("api.anthropic.com", Prod),
            ProviderHost::new("chatgpt.com", Prod),
            ProviderHost::new("api.x.ai", Prod),
            ProviderHost::new(REMOTE_PROXY_GITHUB_COPILOT_HOST, Prod),
        ];
        // Qwen Code's API-key endpoints (`specs/Remote-LLM-Proxy-Goose-Qwen-Copilot.md`
        // § Qwen Code, decision Q54): Alibaba Model Studio (DashScope), whose
        // OpenAI-compatible base `dashscope.aliyuncs.com/compatible-mode/v1` is
        // qwen-code's default, its international and US regions, the Qwen
        // Coding Plan's dedicated `coding[-intl].dashscope.aliyuncs.com/v1`,
        // and OpenAI's API. The order is the matrix's; `dashscope-us` joined
        // with G9. In remote mode the DashScope hosts are session-scoped
        // ([`REMOTE_PROXY_SESSION_SCOPED_HOSTS`]).
        const QWEN: &[ProviderHost] = &[
            ProviderHost::new(REMOTE_PROXY_DASHSCOPE_HOSTS[0], Prod),
            ProviderHost::new(REMOTE_PROXY_DASHSCOPE_HOSTS[1], Prod),
            ProviderHost::new(REMOTE_PROXY_DASHSCOPE_HOSTS[2], Prod),
            ProviderHost::new(REMOTE_PROXY_DASHSCOPE_HOSTS[3], Prod),
            ProviderHost::new(REMOTE_PROXY_DASHSCOPE_HOSTS[4], Prod),
            ProviderHost::new("api.openai.com", Prod),
        ];
        // Goose's API-key providers (`specs/Remote-LLM-Proxy-Goose-Qwen-Copilot.md`
        // § Goose, decision Q53): OpenAI, Anthropic, Google (the Gemini API),
        // xAI and OpenRouter, each on its default host, and ChatGPT's Codex
        // backend for its `chatgpt_codex` provider (Q57). In remote mode
        // `openrouter.ai` is session-scoped
        // ([`REMOTE_PROXY_SESSION_SCOPED_HOSTS`]).
        const GOOSE: &[ProviderHost] = &[
            ProviderHost::new("api.openai.com", Prod),
            ProviderHost::new("api.anthropic.com", Prod),
            ProviderHost::new("generativelanguage.googleapis.com", Prod),
            ProviderHost::new("api.x.ai", Prod),
            ProviderHost::new(REMOTE_PROXY_OPENROUTER_HOST, Prod),
            // Goose's `chatgpt_codex` provider on a held ChatGPT login
            // (decision Q57).
            ProviderHost::new("chatgpt.com", Prod),
        ];
        const GROK: &[ProviderHost] = &[
            ProviderHost::new("cli-chat-proxy.grok.com", Prod),
            ProviderHost::new("api.x.ai", Prod),
            // OAuth/bootstrap host: forward-only (no scripted inference backend),
            // so it is redirected to the loopback MITM but requests are forwarded
            // upstream.
            ProviderHost::forward_only("auth.x.ai", Prod),
        ];
        // Amp's HTTP API on `ampcode.com` carries the Amp account's
        // credential (an API key or the WorkOS access token) as a bearer
        // (`specs/Remote-LLM-Proxy-Coverage.md` G6). Its model turns run on
        // Amp's servers behind the thread gateway WebSocket, which Amp
        // 0.0.1792022479 opens on the same origin
        // (`wss://ampcode.com/actors/gateway/...`, a per-thread `wsToken` in
        // its subprotocol), so it passes through this route too;
        // `static.ampcode.com` (update checks) is not routed. In
        // remote mode `ampcode.com` is session-scoped
        // ([`REMOTE_PROXY_SESSION_SCOPED_HOSTS`]).
        const AMP: &[ProviderHost] = &[ProviderHost::new(REMOTE_PROXY_AMP_HOST, Prod)];
        // Muse's `meta` provider serves the catalog and inference on
        // `api.meta.ai` (specs/3rd-Party-Agents/Muse.md, "API endpoints");
        // `auth.meta.com` is its login host and is never redirected to a
        // scripted backend. Production does not connect-redirect Muse until
        // the campaign's M9, so both are `HermeticTestOnly`.
        const MUSE: &[ProviderHost] = &[
            ProviderHost::new("api.meta.ai", TestOnly),
            ProviderHost::forward_only("auth.meta.com", TestOnly),
        ];
        // ZCode's model endpoints (specs/3rd-Party-Agents/Zai-ZCode.md
        // § Credentials): the Z.ai and BigModel Coding Plan APIs an API-key
        // provider reaches, and ZCode's own plan gateway on `zcode.z.ai`
        // that a membership login reaches. `chat.z.ai` is the OAuth
        // authorize host and is never redirected to a scripted backend.
        // Production does not connect-redirect ZCode until the campaign's
        // M17, so every host is `HermeticTestOnly`.
        const ZCODE: &[ProviderHost] = &[
            ProviderHost::new("api.z.ai", TestOnly),
            ProviderHost::new("open.bigmodel.cn", TestOnly),
            ProviderHost::new("zcode.z.ai", TestOnly),
            ProviderHost::forward_only("chat.z.ai", TestOnly),
        ];
        // MiniMax Code's model endpoints (specs/3rd-Party-Agents/MiniMax-Code.md
        // § Credential switching): the global and China MiniMax APIs, which
        // serve Anthropic-compatible (`/anthropic`) and OpenAI (`/v1`) paths.
        // The OAuth account hosts are unmeasured (campaign M1/M17) and are not
        // listed. Production does not connect-redirect MiniMax Code until the
        // campaign's M17, so every host is `HermeticTestOnly`.
        const MINIMAX_CODE: &[ProviderHost] = &[
            ProviderHost::new("api.minimax.io", TestOnly),
            ProviderHost::new("api.minimaxi.com", TestOnly),
        ];
        // GitHub Copilot CLI's model API (`specs/Remote-LLM-Proxy-Goose-Qwen-Copilot.md`
        // § GitHub Copilot CLI, decision Q55), where it presents its GitHub
        // token. In remote mode it is session-scoped
        // ([`REMOTE_PROXY_SESSION_SCOPED_HOSTS`]). `api.openai.com` stays
        // hermetic-test-only (the matrix cell's BYOK provider).
        //
        // A Copilot plan has its own API host beside it, which Copilot CLI
        // uses once it has read the account's endpoints: Copilot CLI 1.0.105
        // on a Copilot Individual login asked `api.individual.githubcopilot.com`
        // for its models (2026-12-08, SAC-M8). GitHub's allowlist names the
        // three plan hosts (<https://docs.github.com/en/copilot/reference/allowlist-reference>).
        // They share `api.githubcopilot.com`'s addresses, so the capture
        // redirect already reaches them; routing them gives each its own
        // certificate and captures their requests. They are forward-only:
        // no scripted backend emulates them, and the remote proxy, which
        // presents stored credentials only to backend-serviced hosts
        // ([`remote_proxy_provider_hosts`]) and whose fleet CA is constrained
        // to those, does not claim them.
        const COPILOT: &[ProviderHost] = &[
            ProviderHost::new(REMOTE_PROXY_GITHUB_COPILOT_HOST, Prod),
            ProviderHost::forward_only("api.individual.githubcopilot.com", Prod),
            ProviderHost::forward_only("api.business.githubcopilot.com", Prod),
            ProviderHost::forward_only("api.enterprise.githubcopilot.com", Prod),
            ProviderHost::new("api.openai.com", TestOnly),
        ];
        // agy is a Cloud Code client. Stable and daily builds use the public
        // Cloud Code frontends, while business accounts use the Business AI
        // Code service. OAuth and user-info traffic must be observable but
        // never redirected to a caller-provided inference backend. The CLI
        // initializes its Unleash feature catalog before Cloud Code; that host
        // is likewise forward-only outside explicitly hermetic test routing.
        // `agy --remote-agent` manages its cloud Remote Agents over HTTP/2
        // gRPC on `aicode.googleapis.com` with the same Google login
        // (RLP-AREQ9, [`REMOTE_PROXY_AGY_AICODE_HOST`]).
        const ANTIGRAVITY: &[ProviderHost] = &[
            ProviderHost::new("cloudcode-pa.googleapis.com", Prod),
            ProviderHost::new("daily-cloudcode-pa.googleapis.com", Prod),
            ProviderHost::new("businessaicode.googleapis.com", Prod),
            ProviderHost::new(REMOTE_PROXY_AGY_AICODE_HOST, Prod),
            ProviderHost::forward_only("antigravity-unleash.goog", Prod),
            ProviderHost::forward_only("oauth2.googleapis.com", Prod),
            ProviderHost::forward_only("www.googleapis.com", Prod),
        ];

        match self {
            AgentSoftware::Claude => ProviderModel::HostedSubscription { hosts: CLAUDE },
            AgentSoftware::Codex | AgentSoftware::CloudCodex => {
                ProviderModel::HostedSubscription { hosts: CODEX }
            }
            AgentSoftware::CursorCli | AgentSoftware::Cursor => {
                ProviderModel::HostedSubscription { hosts: CURSOR }
            }
            AgentSoftware::Gemini => ProviderModel::HostedSubscription { hosts: GEMINI },
            AgentSoftware::Opencode => ProviderModel::HostedSubscription { hosts: OPENCODE },
            AgentSoftware::Qwen => ProviderModel::HostedSubscription { hosts: QWEN },
            AgentSoftware::Goose => ProviderModel::HostedSubscription { hosts: GOOSE },
            AgentSoftware::Grok => ProviderModel::HostedSubscription { hosts: GROK },
            AgentSoftware::Amp => ProviderModel::HostedSubscription { hosts: AMP },
            AgentSoftware::Muse => ProviderModel::HostedSubscription { hosts: MUSE },
            AgentSoftware::Zcode => ProviderModel::HostedSubscription { hosts: ZCODE },
            AgentSoftware::MinimaxCode => ProviderModel::HostedSubscription {
                hosts: MINIMAX_CODE,
            },
            AgentSoftware::Copilot => ProviderModel::HostedSubscription { hosts: COPILOT },
            AgentSoftware::AntiGravity => ProviderModel::HostedSubscription { hosts: ANTIGRAVITY },
            AgentSoftware::Antigravity => ProviderModel::HostedSubscription { hosts: ANTIGRAVITY },
            // Generic ACP bridge and cloud browser-automation adapters have no
            // local provider host to connect-redirect at this layer.
            AgentSoftware::Acp
            | AgentSoftware::CloudCopilot
            | AgentSoftware::CloudCursor
            | AgentSoftware::CloudJules => ProviderModel::BringYourOwnEndpoint,
        }
    }

    /// Get all agent software variants that support ACP.
    pub fn acp_capable_variants() -> &'static [AgentSoftware] {
        &[
            AgentSoftware::Codex,
            AgentSoftware::Claude,
            AgentSoftware::Opencode,
            AgentSoftware::Goose,
            AgentSoftware::Grok,
            AgentSoftware::MinimaxCode,
            AgentSoftware::CloudCodex,
            AgentSoftware::CloudCopilot,
            AgentSoftware::CloudCursor,
            AgentSoftware::CloudJules,
        ]
    }
}

/// What happens when resuming a session interrupted during sub-agent execution.
///
/// When a session is truncated mid-sub-agent (tool_use dispatched but no tool_result),
/// agents handle the dangling tool call differently on resume.
///
/// Last verified: Apr 30, 2026. Re-check when agent versions change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InterruptedSubAgentResumeBehavior {
    /// Agent silently drops the dangling tool_use and resumes as parent.
    /// - Claude Code 2.1.77: drops silently, no trace in API request.
    /// - Goose 1.23.2: `fix_tool_calling()` removes orphaned requests with logging.
    DropDanglingCall,
    /// Agent synthesizes an error result for the dangling call before sending to API.
    /// - Codex 0.118.0: `ensure_call_outputs_present()` creates "aborted" outputs.
    ///   The model sees the interrupted call + error, giving it context.
    SynthesizeAbortedResult,
    /// Agent includes the dangling tool_use as-is, causing the API to reject with 400.
    /// The session is permanently corrupted without manual intervention.
    /// - OpenCode 1.2.27: known bug (anomalyco/opencode#21326).
    SessionCorrupts,
    /// Agent does not support resume or sub-agents.
    NotApplicable,
}

/// Preferred runtime mechanism for recovering from credential-scoped upstream faults.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CredentialSwitchStrategy {
    /// Rebuild upstream authentication in the proxy and retry without returning
    /// the credential fault to the local agent.
    ProxySideAuth,
    /// Rewrite an Agent Harbor managed local credential helper/file and return
    /// an agent-specific retry-inducing response.
    DynamicCredentialHelper,
    /// No safe runtime credential switching path is known. The caller should
    /// surface a typed halt instead of experimenting against production traffic.
    FailClosed,
}

/// Whether a running agent process re-reads credentials during retry paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CredentialReloadBehavior {
    /// The agent eventually reads the updated credential during its retry path,
    /// but at least one stale retry may occur first.
    DynamicAfterOneStaleRetry,
    /// Credentials are materialized into the active provider/client object.
    CachedForProcess,
    /// The credential is only available through the process environment.
    StaticProcessCredential,
    /// Not yet classified for the tested agent/version.
    Unknown,
}

/// Upstream authentication shape Agent Harbor must mimic for proxy-side switching.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProxyCredentialAuthScheme {
    /// `Authorization: Bearer <token>` for OpenAI-compatible APIs or
    /// subscription-compatible bearer flows, depending on credential mode.
    OpenAiCompatibleBearer,
    /// Anthropic API key (`x-api-key`) or Claude Code OAuth bearer, depending on
    /// the stored credential mode.
    AnthropicApiKeyOrOAuthBearer,
    /// Google Gemini API-key mode (`x-goog-api-key`).
    GoogleApiKeyHeader,
    /// Provider-native API-key mode chosen from stored provider metadata:
    /// OpenAI-compatible bearer, Anthropic `x-api-key`, Google `x-goog-api-key`,
    /// or OpenRouter bearer.
    ProviderNativeApiKey,
    /// GitHub/Copilot bearer token.
    GitHubBearer,
    /// Cursor Agent bearer token on Cursor's gRPC-Web/SSE transport.
    CursorBearer,
    /// Unknown or unsupported authentication shape.
    Unknown,
}

/// Billing model for runtime credential switching.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CredentialBillingModel {
    /// Subscription credentials are the production-preferred path. Do not
    /// silently fall back to metered API keys for subscription-limit recovery.
    SubscriptionPreferred,
    /// The studied runtime path is BYOK/provider API-key based and may be
    /// metered by the upstream provider.
    MeteredApiKey,
    /// No billing model has been safely classified.
    Unknown,
}

/// Subscription authentication protocol Agent Harbor can safely emulate or manage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SubscriptionCredentialProtocol {
    /// Claude Code OAuth bearer token on Anthropic's Claude Code protocol.
    VerifiedClaudeCodeOAuthBearer,
    /// Codex ChatGPT login bearer token against `chatgpt.com/backend-api/codex`.
    VerifiedCodexChatGptBackend,
    /// Gemini Sign in with Google / Code Assist OAuth exists, but AH has not
    /// yet implemented or transparently verified proxy-side token exchange.
    UnverifiedGoogleCodeAssistOAuth,
    /// Cursor browser-login bearer protocol, tied to a fixed tested CLI build.
    FixedVersionCursorBearer,
    /// GitHub Copilot OAuth/PAT bearer protocol, tied to a fixed tested CLI build.
    FixedVersionGitHubCopilotBearer,
    /// The supported runtime path is API-key/provider mode rather than subscription auth.
    NotApplicable,
    /// No subscription authentication protocol has been safely classified.
    Unknown,
}

/// Versioned runtime credential-switching capability for an agent family.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CredentialSwitchingCapability {
    pub preferred_strategy: CredentialSwitchStrategy,
    /// Strategy specifically for subscription-plan credentials and limits.
    /// This can differ from `preferred_strategy` when the implemented runtime
    /// path is API-key based but the agent's production subscription path uses
    /// a different protocol that AH cannot yet emulate.
    pub subscription_strategy: CredentialSwitchStrategy,
    pub fallback_strategy: Option<CredentialSwitchStrategy>,
    pub proxy_auth_scheme: ProxyCredentialAuthScheme,
    pub billing_model: CredentialBillingModel,
    pub subscription_protocol: SubscriptionCredentialProtocol,
    pub reload_behavior: CredentialReloadBehavior,
    pub source_available: bool,
    /// Closed-source agents without a stable public auth contract must be
    /// handled by impersonating a tested version's wire/auth behavior.
    pub requires_fixed_version_impersonation: bool,
    pub verified_version: &'static str,
    pub last_verified: &'static str,
}

/// Whether Agent Harbor's Extras translation layer can host one Extra *piece*
/// (a skill file, an MCP server, or a plugin) on a given agent — and, when it
/// can, the concrete native surface it materializes to.
///
/// Honest-unknown discipline (Agent-Capability-Model): a piece is only
/// [`Supported`](ExtensionPieceSupport::Supported) when a verified materialization
/// surface exists; [`Unsupported`](ExtensionPieceSupport::Unsupported) is a hard
/// "cannot host"; [`Unverified`](ExtensionPieceSupport::Unverified) is an explicit
/// "not yet confirmed" that the feasibility gate surfaces rather than
/// pretending the piece is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtensionPieceSupport {
    /// The translator hosts this piece; `native_surface` names where it lands
    /// (e.g. `.claude/skills/<name>/SKILL.md`, `.mcp.json`, `config.toml`).
    Supported {
        /// A human-readable name for the native surface the piece materializes
        /// to, used in diagnostics and provenance.
        native_surface: &'static str,
    },
    /// The agent cannot host this piece at all (no local materialization
    /// surface exists — e.g. the browser-automation cloud adapters).
    Unsupported,
    /// The translator has not yet verified a surface for this piece on this
    /// agent/version. Never treated as a silent yes.
    Unverified,
}

impl ExtensionPieceSupport {
    /// Whether the piece is hosted (has a verified native surface).
    pub fn is_supported(&self) -> bool {
        matches!(self, ExtensionPieceSupport::Supported { .. })
    }

    /// The native surface name when [`Supported`](ExtensionPieceSupport::Supported),
    /// otherwise `None`.
    pub fn native_surface(&self) -> Option<&'static str> {
        match self {
            ExtensionPieceSupport::Supported { native_surface } => Some(native_surface),
            _ => None,
        }
    }
}

/// Version-aware capability facet describing which Extra pieces an agent can
/// host natively via the Extras translation layer.
///
/// See [`AgentSoftware::extra_translation_capability`] for the per-agent
/// population and the honest-unknown rationale. Carries the
/// `verified_version` the facets were validated against (mirroring
/// [`CredentialSwitchingCapability`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExtensionTranslationCapability {
    /// Plugin/extension hosting facet.
    pub plugins: ExtensionPieceSupport,
    /// The agent build these facets were verified against.
    pub verified_version: &'static str,
    /// ISO date the facets were last verified.
    pub last_verified: &'static str,
}

/// The provider/subscription model an agent ships with.
///
/// See [`AgentSoftware::provider_model`] for the per-agent population and the
/// design rationale. This drives:
///
/// - **Command behavior** — whether provider connect-redirect routing applies
///   and which provider host(s) to redirect (production launch path).
/// - **Test-matrix behavior** — which cells/paths apply. A
///   `BringYourOwnEndpoint` agent needs no provider connect-redirect, so its
///   cells skip the MITM / connect-redirect setup entirely.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderModel {
    /// The agent bundles its OWN hosted LLM provider/subscription: a fixed
    /// production host set Agent Harbor targets via connect-redirect. `hosts` is
    /// the ordered, canonical connect-redirect set — the single source of truth
    /// for provider routing.
    HostedSubscription {
        /// Ordered provider hosts, each tagged with the scope at which Agent
        /// Harbor redirects it (`Production` vs `HermeticTestOnly`).
        hosts: &'static [ProviderHost],
    },
    /// The agent has NO hosted vendor subscription of its own: a
    /// bring-your-own-endpoint client (e.g. Crush) that dials whatever provider
    /// the user configures, or an internal bridge / cloud adapter with no local
    /// provider connect-redirect. No provider connect-redirect applies.
    BringYourOwnEndpoint,
}

impl ProviderModel {
    /// The full ordered connect-redirect host set (empty for
    /// `BringYourOwnEndpoint`). This is the hermetic *superset*: every host the
    /// test matrix redirects so an un-gated cell can never escape to a real
    /// provider.
    pub fn connect_redirect_hosts(&self) -> &'static [ProviderHost] {
        match self {
            ProviderModel::HostedSubscription { hosts } => hosts,
            ProviderModel::BringYourOwnEndpoint => &[],
        }
    }

    /// The subset of connect-redirect hosts Agent Harbor actively targets on the
    /// production launch path (`ProviderHostScope::Production`). This excludes
    /// hosts that exist only to keep hermetic test cells from escaping.
    pub fn production_redirect_hosts(&self) -> impl Iterator<Item = &'static ProviderHost> {
        self.connect_redirect_hosts()
            .iter()
            .filter(|h| h.scope == ProviderHostScope::Production)
    }

    /// Whether this agent bundles a hosted vendor subscription.
    pub fn has_hosted_subscription(&self) -> bool {
        matches!(self, ProviderModel::HostedSubscription { .. })
    }
}

/// A single provider host in an agent's connect-redirect set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderHost {
    /// The bare hostname (no scheme/port), e.g. `api.anthropic.com`.
    pub host: &'static str,
    /// The scope at which Agent Harbor connect-redirects this host.
    pub scope: ProviderHostScope,
    /// Forward-only bootstrap/OAuth host (e.g. `auth.x.ai`): the connect is
    /// redirected to the loopback MITM, but requests are forwarded upstream with
    /// no scripted inference backend attached.
    pub forward_only: bool,
}

impl ProviderHost {
    /// A backend-serviced provider host at the given scope.
    pub const fn new(host: &'static str, scope: ProviderHostScope) -> Self {
        Self {
            host,
            scope,
            forward_only: false,
        }
    }

    /// A forward-only bootstrap/OAuth provider host at the given scope.
    pub const fn forward_only(host: &'static str, scope: ProviderHostScope) -> Self {
        Self {
            host,
            scope,
            forward_only: true,
        }
    }
}

/// When Agent Harbor connect-redirects a given provider host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderHostScope {
    /// Host Agent Harbor actively connect-redirects on the production launch path.
    Production,
    /// Host redirected ONLY for hermetic test safety — part of the test-matrix
    /// superset so an un-gated cell can never reach the real provider, but not
    /// part of the production connect-redirect set.
    HermeticTestOnly,
}

/// The token endpoint hosts of the logins a remote LLM proxy refreshes for
/// its devices: the rotating logins it holds (Codex ChatGPT logins at
/// `auth.openai.com`, `grok login` OIDC logins at `auth.x.ai`, Amp OAuth
/// logins at `authapi.ampcode.com`, Claude Code's claude.ai logins at
/// `platform.claude.com`, decision Q40) and agy's and Gemini CLI's Google logins
/// (`oauth2.googleapis.com`, decisions Q32 and Q48).
///
/// The remote proxy intercepts them although it injects no credential there:
/// it answers a device agent's refresh grant that carries the placeholder
/// refresh token itself and refuses every other login request
/// (`specs/Remote-LLM-Proxy-Placeholder-Logins.md` § What the device's agent sees, decision
/// Q26), so the agent's own refresh never reaches the provider.
pub const REMOTE_PROXY_AUTH_HOSTS: [&str; 5] = [
    "auth.openai.com",
    "auth.x.ai",
    "oauth2.googleapis.com",
    REMOTE_PROXY_AMP_AUTH_HOST,
    REMOTE_PROXY_CLAUDE_AUTH_HOST,
];

/// The token endpoint host of Claude Code's claude.ai subscription login
/// (`POST /v1/oauth/token`, Claude Code's `TOKEN_URL` since at least
/// 2.1.77; `specs/Remote-LLM-Proxy-Coverage.md` G2, decision Q40). One of
/// [`REMOTE_PROXY_AUTH_HOSTS`], and session-scoped
/// ([`REMOTE_PROXY_SESSION_SCOPED_HOSTS`]): the host also serves the
/// Claude Console and the OAuth authorization pages, which every other
/// session's processes keep reaching directly. An optional CA host
/// ([`remote_proxy_optional_ca_hosts`]): a CA from before G2 refuses a
/// held Claude login with `remote_proxy_ca_rotation_required`.
pub const REMOTE_PROXY_CLAUDE_AUTH_HOST: &str = "platform.claude.com";

/// Amp's HTTP API host, where the proxy presents an Amp account's
/// credential (`specs/Remote-LLM-Proxy-Coverage.md` G6). Session-scoped
/// ([`REMOTE_PROXY_SESSION_SCOPED_HOSTS`]): only the `amp` agent uses it, and
/// an `amp` started from another agent's session keeps its own login. An
/// optional CA host ([`remote_proxy_optional_ca_hosts`]): it joined the
/// intercepted set after the first proxy CAs were generated.
pub const REMOTE_PROXY_AMP_HOST: &str = "ampcode.com";

/// The token endpoint host of Amp's OAuth login (WorkOS User Management,
/// `POST /user_management/authenticate`; `specs/3rd-Party-Agents/Amp.md`
/// § Credentials). One of [`REMOTE_PROXY_AUTH_HOSTS`], and session-scoped
/// like [`REMOTE_PROXY_AMP_HOST`].
pub const REMOTE_PROXY_AMP_AUTH_HOST: &str = "authapi.ampcode.com";

/// The hosts a remote LLM proxy intercepts so that an agent can look up the
/// identity of the login the proxy serves, with that login's own token:
/// Google's user info for agy (`GET /oauth2/v2/userinfo`, without which agy
/// 1.4.5 refuses to start: "Eligibility check failed: failed to fetch user
/// info"; decision Q32). The proxy forwards only those identity requests
/// there and refuses every other path, because the host serves every Google
/// API (`specs/Remote-LLM-Proxy-Google-Logins.md` § Google OAuth logins (agy)).
pub const REMOTE_PROXY_IDENTITY_HOSTS: [&str; 1] = ["www.googleapis.com"];

/// GitHub Copilot's inference API, where OpenCode's Copilot login (a static
/// `gho_` GitHub OAuth token; `specs/Remote-LLM-Proxy-Coverage.md` G5) and a
/// `copilot` account's GitHub token (decision Q55) are presented. The remote
/// proxy routes it only for sessions on such an account: it is session-scoped
/// ([`REMOTE_PROXY_SESSION_SCOPED_HOSTS`]), because editors, `gh` extensions
/// and a `copilot` started from another agent's session reach it with the
/// device's own GitHub login, and it is an optional CA host
/// ([`remote_proxy_optional_ca_hosts`]), because it joined the intercepted
/// set after the first proxy CAs were generated.
pub const REMOTE_PROXY_GITHUB_COPILOT_HOST: &str = "api.githubcopilot.com";

/// OpenRouter's API host, where a Goose OpenRouter key is presented
/// (`specs/Remote-LLM-Proxy-Goose-Qwen-Copilot.md` § Goose, decision Q53).
/// Session-scoped ([`REMOTE_PROXY_SESSION_SCOPED_HOSTS`]): only a session on
/// a Goose OpenRouter account forwards it, because other processes reach it
/// with their own keys. An optional CA host ([`remote_proxy_optional_ca_hosts`]):
/// it joined the intercepted set with G9.
pub const REMOTE_PROXY_OPENROUTER_HOST: &str = "openrouter.ai";

/// Alibaba Model Studio's (DashScope's) OpenAI-compatible hosts, where a
/// Qwen Code API key is presented (`specs/Remote-LLM-Proxy-Goose-Qwen-Copilot.md`
/// § Qwen Code, decision Q54): the Qwen Coding Plan's two hosts, then the
/// Beijing (default), Singapore and US regions. Session-scoped
/// ([`REMOTE_PROXY_SESSION_SCOPED_HOSTS`]): only a session on a Qwen account
/// of that endpoint forwards them. Optional CA hosts
/// ([`remote_proxy_optional_ca_hosts`]): they joined the intercepted set
/// with G9.
pub const REMOTE_PROXY_DASHSCOPE_HOSTS: [&str; 5] = [
    "coding.dashscope.aliyuncs.com",
    "coding-intl.dashscope.aliyuncs.com",
    "dashscope.aliyuncs.com",
    "dashscope-intl.aliyuncs.com",
    "dashscope-us.aliyuncs.com",
];

/// agy's cloud Remote Agents host (`agy --remote-agent`; HTTP/2 gRPC under
/// `/google.gca.aicode.v1main.*`, `specs/Remote-LLM-Proxy.md` RLP-AREQ9),
/// where the proxy presents agy's Google access token like on its Cloud Code
/// hosts. An optional CA host ([`remote_proxy_optional_ca_hosts`]): it joined
/// the intercepted set with RLP-AREQ9, so a CA from before then keeps serving
/// agy's Cloud Code hosts and refuses a `CONNECT` to this host with
/// `remote_proxy_ca_rotation_required` until it is rotated. Not
/// session-scoped: like the Cloud Code hosts, nothing but agy uses it.
pub const REMOTE_PROXY_AGY_AICODE_HOST: &str = "aicode.googleapis.com";

/// The intercepted hosts that joined the set after the first remote proxy
/// CAs were generated ([`REMOTE_PROXY_AUTH_HOSTS`],
/// [`REMOTE_PROXY_IDENTITY_HOSTS`], and the provider hosts added since). A CA
/// may lack any of them: the proxy then does not route that host and refuses
/// the logins that need it, and a `CONNECT` to it, with
/// `remote_proxy_ca_rotation_required` (decision Q26, per host since Q32),
/// rather than refusing to start.
pub fn remote_proxy_optional_ca_hosts() -> impl Iterator<Item = &'static str> {
    REMOTE_PROXY_AUTH_HOSTS
        .into_iter()
        .chain(REMOTE_PROXY_IDENTITY_HOSTS)
        .chain([
            REMOTE_PROXY_GITHUB_COPILOT_HOST,
            REMOTE_PROXY_AMP_HOST,
            REMOTE_PROXY_OPENROUTER_HOST,
            REMOTE_PROXY_AGY_AICODE_HOST,
        ])
        .chain(REMOTE_PROXY_DASHSCOPE_HOSTS)
}

/// The intercepted hosts the device relay forwards to the remote proxy only
/// for a session whose placeholder login needs them (the Google logins of agy
/// and Gemini CLI: their token endpoint and identity host, decisions Q32 and
/// Q48), and otherwise tunnels from the device like any other host.
///
/// Google's OAuth and API hosts are used by far more than the agents the
/// proxy serves: any process the agent starts (`gcloud`, Google client
/// libraries, a `curl` of a Google API) reaches them with the device's own
/// Google credentials. The proxy answers only a placeholder refresh on
/// `oauth2.googleapis.com` and only the user-info lookup on
/// `www.googleapis.com`, so routing them for every session would break that
/// traffic for every agent (`specs/Remote-LLM-Proxy-Google-Logins.md` § Google OAuth logins
/// (agy), "Hosts").
///
/// GitHub Copilot's API ([`REMOTE_PROXY_GITHUB_COPILOT_HOST`], OpenCode's
/// Copilot login and `copilot` accounts) is session-scoped for the same
/// reason: editors, `gh` extensions and a `copilot` another agent runs reach
/// it with the device's own GitHub login.
///
/// OpenRouter's API ([`REMOTE_PROXY_OPENROUTER_HOST`]) and DashScope's hosts
/// ([`REMOTE_PROXY_DASHSCOPE_HOSTS`]) are forwarded only for sessions on a
/// Goose OpenRouter key or a Qwen Code key of that endpoint (G9): other
/// processes reach them with their own keys.
///
/// Amp's API and token hosts ([`REMOTE_PROXY_AMP_HOST`],
/// [`REMOTE_PROXY_AMP_AUTH_HOST`]) are forwarded for `amp` sessions only
/// (G6): an `amp` another agent runs keeps reaching them with its own login.
///
/// Claude Code's token host ([`REMOTE_PROXY_CLAUDE_AUTH_HOST`]) is forwarded
/// for sessions on a held Claude login only (G2, Q40): it is also the
/// Claude Console, which a `claude /login` or a browser reaches directly.
pub const REMOTE_PROXY_SESSION_SCOPED_HOSTS: [&str; 12] = [
    "oauth2.googleapis.com",
    "www.googleapis.com",
    REMOTE_PROXY_GITHUB_COPILOT_HOST,
    REMOTE_PROXY_AMP_HOST,
    REMOTE_PROXY_AMP_AUTH_HOST,
    REMOTE_PROXY_CLAUDE_AUTH_HOST,
    REMOTE_PROXY_OPENROUTER_HOST,
    REMOTE_PROXY_DASHSCOPE_HOSTS[0],
    REMOTE_PROXY_DASHSCOPE_HOSTS[1],
    REMOTE_PROXY_DASHSCOPE_HOSTS[2],
    REMOTE_PROXY_DASHSCOPE_HOSTS[3],
    REMOTE_PROXY_DASHSCOPE_HOSTS[4],
];

/// The hosts the device relay of one session forwards to the remote proxy:
/// [`remote_proxy_intercept_hosts`] without the
/// [`REMOTE_PROXY_SESSION_SCOPED_HOSTS`] the session does not name in
/// `session_hosts` (the hosts its placeholder login needs). Sorted and
/// deduplicated; a name outside the intercepted set is ignored, so the relay
/// can never be made to forward a host the proxy's CA cannot sign for.
pub fn remote_proxy_relay_hosts<S: AsRef<str>>(session_hosts: &[S]) -> Vec<&'static str> {
    remote_proxy_intercept_hosts()
        .into_iter()
        .filter(|host| {
            !REMOTE_PROXY_SESSION_SCOPED_HOSTS.contains(host)
                || session_hosts
                    .iter()
                    .any(|named| named.as_ref().trim().eq_ignore_ascii_case(host))
        })
        .collect()
}

/// The provider hosts a remote LLM proxy intercepts: the single source for
/// both its route table and the name constraints of its CA.
///
/// This is [`remote_proxy_provider_hosts`] plus [`REMOTE_PROXY_AUTH_HOSTS`]
/// and [`REMOTE_PROXY_IDENTITY_HOSTS`].
/// Other forward-only hosts (OAuth and bootstrap endpoints) carry nothing
/// the proxy injects or answers, so a remote proxy does not terminate TLS for
/// them and its CA must not be able to impersonate them.
///
/// The result is deduplicated and sorted, so it does not depend on the order
/// of [`AgentSoftware::all`] or of the per-agent host tables. Deriving the
/// route table and the CA's permitted DNS subtrees from this one function is
/// what keeps them from drifting apart
/// (`specs/Remote-LLM-Proxy.md` § The proxy service; RFC 5280 §4.2.1.10,
/// <https://www.rfc-editor.org/rfc/rfc5280#section-4.2.1.10>).
pub fn remote_proxy_intercept_hosts() -> Vec<&'static str> {
    let mut hosts: std::collections::BTreeSet<&'static str> =
        remote_proxy_provider_hosts().into_iter().collect();
    hosts.extend(remote_proxy_optional_ca_hosts());
    hosts.into_iter().collect()
}

/// The hosts a remote LLM proxy presents a stored credential to: the union,
/// over every [`AgentSoftware`] variant, of the
/// [`ProviderModel::production_redirect_hosts`] that are **not**
/// [`ProviderHost::forward_only`]. `HermeticTestOnly` hosts are excluded
/// because production does not route them at all. Sorted and deduplicated.
pub fn remote_proxy_provider_hosts() -> Vec<&'static str> {
    let hosts: std::collections::BTreeSet<&'static str> = AgentSoftware::all()
        .iter()
        .flat_map(|agent| agent.provider_model().production_redirect_hosts())
        .filter(|provider_host| !provider_host.forward_only)
        .map(|provider_host| provider_host.host)
        .collect();
    hosts.into_iter().collect()
}

/// agy's Unleash feature-flag catalog host
/// (`specs/3rd-Party-Agents/AntiGravity.md` § Through the remote LLM proxy,
/// "Before Cloud Code"): agy 1.4.5 reaches it (and `play.googleapis.com`, its
/// updater and the Playwright download hosts) before its first model
/// request, forward-only and needless to complete a turn, outside
/// [`REMOTE_PROXY_AUTH_HOSTS`] and [`REMOTE_PROXY_IDENTITY_HOSTS`].
///
/// It is deliberately **not** one of [`remote_proxy_optional_ca_hosts`]: that
/// would widen the single fleet CA's name constraints to cover it, which is
/// the fleet-wide blast-radius increase decision Q113 rejects. A remote
/// proxy instead signs a leaf for it under a second, narrowly-scoped CA
/// ([`remote_proxy_second_ca_hosts`], `specs/Remote-LLM-Proxy-Trust.md`
/// § Per-host CA selection).
pub const REMOTE_PROXY_AGY_UNLEASH_HOST: &str = "antigravity-unleash.goog";

/// The hosts a remote LLM proxy routes under a CA other than the fleet CA
/// ([`remote_proxy_intercept_hosts`]): each is narrowly scoped to its own CA
/// (least privilege — a leaked key signs for only that CA's own hosts), per
/// decision Q113. Currently just [`REMOTE_PROXY_AGY_UNLEASH_HOST`].
///
/// Disjoint from [`remote_proxy_intercept_hosts`] by construction
/// (`remote_proxy_intercept_hosts_and_second_ca_hosts_are_disjoint`): a host
/// never appears in both, so a host's CA is never ambiguous.
pub fn remote_proxy_second_ca_hosts() -> impl Iterator<Item = &'static str> {
    [REMOTE_PROXY_AGY_UNLEASH_HOST].into_iter()
}

/// Every host a remote LLM proxy routes (admits a `CONNECT` for and
/// intercepts), under any CA: the fleet CA's [`remote_proxy_intercept_hosts`]
/// plus [`remote_proxy_second_ca_hosts`]. Sorted and deduplicated.
///
/// This is the route-table source; the two name-constraint sets (one per CA)
/// are built from the two functions it unions, never from this one, so a
/// leaked key of either CA still covers only its own narrower host set.
pub fn remote_proxy_all_routed_hosts() -> Vec<&'static str> {
    let mut hosts: std::collections::BTreeSet<&'static str> =
        remote_proxy_intercept_hosts().into_iter().collect();
    hosts.extend(remote_proxy_second_ca_hosts());
    hosts.into_iter().collect()
}

/// Software and version combination for an agent
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AgentSoftwareBuild {
    /// The software type
    pub software: AgentSoftware,
    /// Version string (e.g., "latest", "1.0.0", "sonnet", "gpt-5")
    #[serde(default = "default_version")]
    pub version: String,
}

/// Agent configuration for task execution
///
/// Supports three JSON/TOML shapes for deserialization:
///
/// **Native (Rust) format:**
/// ```json
/// { "agent": { "software": "Opencode", "version": "latest" }, "model": "sonnet", "count": 1 }
/// ```
///
/// **TypeScript client format:**
/// ```json
/// { "type": "opencode", "version": "latest", "settings": { "model": "sonnet" } }
/// ```
///
/// **Flat (configuration-file) format** — the spelling
/// `specs/Configuration.md` §Keys (`default-agents`) says "is read as well"
/// and the one `specs/TUI-PRD.md` §Configuration's own example writes:
/// ```json
/// { "software": "claude", "model": "sonnet", "count": 1 }
/// ```
///
/// `model` defaults to the empty string in all three shapes, as do `version`
/// (`latest`) and `count` (`1`).
//
// `model`'s default: an entry without one is meaningful. `ah session new`
// resolves only the agent *software* from `default-agents`
// (`choose_session_agent`) and lets the agent's own CLI pick its default model,
// so requiring a model there would make a caller invent a value nothing reads.
// The TypeScript shape has always produced `""` for a payload whose `settings`
// carries no `model`, so this is the other two shapes agreeing with it rather
// than a new in-band value.
//
// # Why the schema is generated from the deserializer
//
// `schemars::JsonSchema` for this type delegates to `AgentChoiceHelper`, the
// **same** definition `Deserialize` uses. It used to be a separate `derive` on
// the fields below, and the two drifted: the derived schema required `agent`
// and `model` and enumerated `AgentSoftware`'s PascalCase variant names, so
// every documented `default-agents` spelling failed `config_core`'s layer
// validation and — before `config_core::LayerLoadError` was reported — took the
// entire configuration file silently with it.
//
// Kept out of the doc comment because that text is published as this type's
// OpenAPI `description` (`ah_rest_api_contract::openapi_schema`), where
// implementation rationale does not belong.
#[derive(Debug, Clone, PartialEq, Serialize, validator::Validate)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AgentChoice {
    /// The agent software and version
    pub agent: AgentSoftwareBuild,
    /// Model identifier string (e.g., "sonnet", "gpt-5", "claude-3.5-sonnet")
    pub model: String,
    #[serde(default = "default_count")]
    #[validate(range(min = 1, message = "Count must be at least 1"))]
    pub count: usize,
    #[serde(skip_serializing_if = "std::collections::HashMap::is_empty", default)]
    pub settings: std::collections::HashMap<String, serde_json::Value>,
    /// Display name for UI purposes (optional, will be derived if not provided)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// Optional typed ACP stdio launch command when this entry represents an ACP server
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp_stdio_launch_command: Option<AcpLaunchCommand>,
    /// The tier NAME this entry answers to (M19,
    /// `Task-Orchestration-SDK.md` §"Requirements, not resources").
    ///
    /// This is the user's half of the tier indirection: `agents[]` maps tier
    /// names to concrete agents and models at TASK CREATION, and a Manager
    /// afterwards names only the tier. A Manager naming `o3` would be an
    /// escalation; a Manager naming `heavy` is a judgment about the work,
    /// resolved against a mapping the user wrote.
    ///
    /// `None` means "this entry answers to no tier by name". A task where NO
    /// entry declares a tier resolves every tier to its default agent, so an
    /// existing task keeps working unchanged; a task where SOME entry declares
    /// one refuses an unknown tier rather than falling back to the most
    /// capable agent, which would be a privilege escalation with a friendly
    /// name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
}

/// The agent-software spelling a **configuration document** may use, still
/// unresolved.
///
/// Deliberately a `String` here and resolved by
/// [`AgentSoftware::from_config_spelling`] in [`AgentChoice::deserialize`]
/// rather than in this type's own `Deserialize`, for the diagnostic.
/// `AgentChoiceHelper` is `#[serde(untagged)]`, and serde replaces a variant's
/// own error with `data did not match any variant of untagged enum …`. Deciding
/// the *shape* structurally (does it carry `agent`, `type`, or `software`?) and
/// the *spelling* afterwards is what lets a typo answer
/// `unknown agent software: 'clade'` instead.
///
/// Its [`JsonSchema`](schemars::JsonSchema) is a plain described string, and
/// that is deliberate rather than lazy. `AgentSoftware`'s derived schema
/// enumerated the PascalCase variant names while its flexible parser accepts
/// the case-insensitive, punctuation-insensitive alias registry; a JSON Schema
/// `enum` cannot express that set without restating the registry, and a
/// restatement is the drift that made every documented `default-agents`
/// spelling invalid in the first place. The spelling therefore has exactly one
/// authority — the registry, read by `from_config_spelling` — and an unknown
/// spelling is refused where it is interpreted rather than by voiding the whole
/// layer that carries it.
#[derive(Debug, Clone, Deserialize)]
#[serde(transparent)]
struct AgentSoftwareSpelling(String);

impl schemars::JsonSchema for AgentSoftwareSpelling {
    fn schema_name() -> String {
        "AgentSoftwareSpelling".to_string()
    }

    fn json_schema(_generator: &mut schemars::gen::SchemaGenerator) -> schemars::schema::Schema {
        schemars::schema::SchemaObject {
            instance_type: Some(schemars::schema::InstanceType::String.into()),
            metadata: Some(Box::new(schemars::schema::Metadata {
                description: Some(
                    "An agent's name as the command line spells it (`claude`, `codex`, \
                     `claude-code`, …) or its exact variant name (`Claude`). Matching is the \
                     alias registry's: case-insensitive and insensitive to `-`/`_`."
                        .to_string(),
                ),
                ..Default::default()
            })),
            ..Default::default()
        }
        .into()
    }
}

impl AgentSoftwareSpelling {
    /// Resolve the spelling, or say which spelling could not be read.
    fn resolve<E: serde::de::Error>(&self) -> Result<AgentSoftware, E> {
        AgentSoftware::from_config_spelling(&self.0).ok_or_else(|| {
            serde::de::Error::custom(format!("unknown agent software: '{}'", self.0))
        })
    }
}

/// [`AgentSoftwareBuild`] read with the configuration spelling of `software`.
#[derive(Deserialize, schemars::JsonSchema)]
struct ConfigAgentSoftwareBuild {
    /// The software type
    software: AgentSoftwareSpelling,
    /// Version string (e.g., "latest", "1.0.0", "sonnet", "gpt-5")
    #[serde(default = "default_version")]
    version: String,
}

impl ConfigAgentSoftwareBuild {
    fn resolve<E: serde::de::Error>(self) -> Result<AgentSoftwareBuild, E> {
        Ok(AgentSoftwareBuild {
            software: self.software.resolve()?,
            version: self.version,
        })
    }
}

/// Helper enum for deserializing AgentChoice from multiple JSON formats.
///
/// Uses `#[serde(untagged)]` to try each variant in order.
///
/// This is also where [`AgentChoice`]'s JSON Schema comes from — see that
/// type's "Why the schema is generated from the deserializer" comment. Keep the two
/// derives together on this one definition: a shape added here must become a
/// shape the schema admits in the same edit, which is what the previous
/// arrangement could not guarantee.
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
enum AgentChoiceHelper {
    /// Native Rust format: `{ "agent": { ... }, "model": "...", ... }`
    Native {
        agent: ConfigAgentSoftwareBuild,
        #[serde(default)]
        model: String,
        #[serde(default = "default_count")]
        count: usize,
        #[serde(default)]
        settings: std::collections::HashMap<String, serde_json::Value>,
        display_name: Option<String>,
        #[serde(default)]
        acp_stdio_launch_command: Option<AcpLaunchCommand>,
        #[serde(default)]
        tier: Option<String>,
    },
    /// TypeScript client format: `{ "type": "opencode", "version": "latest", "settings": { "model": "sonnet" } }`
    TypeScript {
        #[serde(rename = "type")]
        agent_type: String,
        #[serde(default = "default_version")]
        version: String,
        #[serde(default)]
        settings: std::collections::HashMap<String, serde_json::Value>,
        #[serde(default = "default_count")]
        count: usize,
        display_name: Option<String>,
        #[serde(default, rename = "acpStdioLaunchCommand")]
        acp_stdio_launch_command: Option<AcpLaunchCommand>,
        #[serde(default)]
        tier: Option<String>,
    },
    /// Flat configuration-file format: `{ "software": "claude", "model": "sonnet", "count": 1 }`.
    ///
    /// Last, so a document carrying `agent` or `type` is read as the shape it
    /// names even if it also carries a stray `software` key.
    Flat {
        software: AgentSoftwareSpelling,
        #[serde(default = "default_version")]
        version: String,
        #[serde(default)]
        model: String,
        #[serde(default = "default_count")]
        count: usize,
        #[serde(default)]
        settings: std::collections::HashMap<String, serde_json::Value>,
        display_name: Option<String>,
        #[serde(default)]
        acp_stdio_launch_command: Option<AcpLaunchCommand>,
        #[serde(default)]
        tier: Option<String>,
    },
}

impl schemars::JsonSchema for AgentChoice {
    fn schema_name() -> String {
        "AgentChoice".to_string()
    }

    fn json_schema(generator: &mut schemars::gen::SchemaGenerator) -> schemars::schema::Schema {
        // Delegated, not restated: see this type's
        // "Why the schema is generated from the deserializer" comment.
        <AgentChoiceHelper as schemars::JsonSchema>::json_schema(generator)
    }
}

impl<'de> Deserialize<'de> for AgentChoice {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let helper = AgentChoiceHelper::deserialize(deserializer)?;
        match helper {
            AgentChoiceHelper::Native {
                agent,
                model,
                count,
                settings,
                display_name,
                acp_stdio_launch_command,
                tier,
            } => Ok(AgentChoice {
                agent: agent.resolve()?,
                model,
                count,
                settings,
                display_name,
                acp_stdio_launch_command,
                tier,
            }),
            AgentChoiceHelper::Flat {
                software,
                version,
                model,
                count,
                settings,
                display_name,
                acp_stdio_launch_command,
                tier,
            } => Ok(AgentChoice {
                agent: AgentSoftwareBuild {
                    software: software.resolve()?,
                    version,
                },
                model,
                count,
                settings,
                display_name,
                acp_stdio_launch_command,
                tier,
            }),
            AgentChoiceHelper::TypeScript {
                agent_type,
                version,
                settings,
                count,
                display_name,
                acp_stdio_launch_command,
                tier,
            } => {
                let software = AgentSoftware::from_str_flexible(&agent_type).ok_or_else(|| {
                    serde::de::Error::custom(format!("unknown agent type: '{agent_type}'"))
                })?;

                // Extract "model" from settings if present
                let model =
                    settings.get("model").and_then(|v| v.as_str()).unwrap_or("").to_string();

                // Pass through remaining settings (excluding "model" which was promoted)
                let remaining_settings: std::collections::HashMap<String, serde_json::Value> =
                    settings.into_iter().filter(|(k, _)| k != "model").collect();

                Ok(AgentChoice {
                    agent: AgentSoftwareBuild { software, version },
                    model,
                    count,
                    settings: remaining_settings,
                    display_name,
                    acp_stdio_launch_command,
                    tier,
                })
            }
        }
    }
}

fn default_version() -> String {
    "latest".to_string()
}

fn default_count() -> usize {
    1
}

impl AgentChoice {
    /// Get the display name for this agent, either from the display_name field or derived from software and model
    pub fn display_name(&self) -> String {
        self.display_name
            .clone()
            .unwrap_or_else(|| format!("{:?} {}", self.agent.software, self.model))
    }

    /// The account this entry's launch chose (`settings.account` pins it,
    /// `settings.accountsStrategy` names a strategy; neither is the default
    /// `balanced`). See [`crate::launch_account`].
    pub fn account_choice(
        &self,
    ) -> Result<crate::launch_account::AccountChoice, crate::launch_account::AccountChoiceError>
    {
        crate::launch_account::AccountChoice::from_settings(&self.settings)
    }
}

/// Specific capabilities that agents can have
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub enum AgentCapability {
    /// TODO
    /// These are placeholder example capabilities.
    /// We are not using them to make any decisions yet.
    /// Feel free to empty the list once we start making actual decisions based
    /// on real differences in the agent software that affect Agent Harbor.

    /// Code generation capabilities
    CodeGeneration,
    /// File editing capabilities
    FileEditing,
    /// Terminal/shell access
    TerminalAccess,
    /// Autonomous execution without user intervention
    AutonomousExecution,
    /// Search and replace operations
    SearchReplace,
    /// Code review and analysis
    CodeReview,
    /// Test generation and execution
    TestGeneration,
    /// Documentation generation
    DocumentationGeneration,
    /// Multi-file operations
    MultiFileOperations,
    /// Interactive debugging
    InteractiveDebugging,
}

/// Detailed information about an AI model
///
/// Used for model listing and selection in agent commands.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct ModelInfo {
    /// Model identifier (e.g., "claude-sonnet-4.5", "gpt-5")
    pub id: String,

    /// Human-readable name (optional)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,

    /// Model description (optional)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,

    /// Provider name (e.g., "anthropic", "openai")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,

    /// Whether this is the default model for the agent
    #[serde(default)]
    pub is_default: bool,

    /// Context window size in tokens (optional)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
}

impl ModelInfo {
    /// Create a new ModelInfo with just the ID
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: None,
            description: None,
            provider: None,
            is_default: false,
            context_window: None,
        }
    }

    /// Set the model as default
    pub fn with_default(mut self, is_default: bool) -> Self {
        self.is_default = is_default;
        self
    }

    /// Set the provider name
    pub fn with_provider(mut self, provider: impl Into<String>) -> Self {
        self.provider = Some(provider.into());
        self
    }

    /// Set the human-readable name
    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Set the description
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Set the description from an Option
    pub fn with_description_opt(mut self, description: Option<String>) -> Self {
        self.description = description;
        self
    }

    /// Set the context window size
    pub fn with_context_window(mut self, context_window: u64) -> Self {
        self.context_window = Some(context_window);
        self
    }
}

/// Agent capabilities and metadata
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AgentCapabilities {
    /// Supported model identifiers
    pub supported_models: Vec<String>,
    /// Whether this agent supports multi-instance execution
    #[serde(default)]
    pub supports_multi_instance: bool,
    /// Whether this agent supports custom settings
    #[serde(default)]
    pub supports_custom_settings: bool,
    /// Agent-specific capabilities
    #[serde(default)]
    pub capabilities: Vec<AgentCapability>,
}

/// Agent metadata including capabilities and configuration defaults
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AgentMetadata {
    /// The agent software and version
    pub agent: AgentSoftwareBuild,
    /// Display name for UI purposes
    pub display_name: String,
    /// Description of what this agent does
    pub description: String,
    /// Whether this agent is experimental
    #[serde(default)]
    pub experimental: bool,
    /// Agent capabilities
    pub capabilities: AgentCapabilities,
    /// Default model to use if not specified
    pub default_model: String,
    /// Optional ACP stdio launch command for agents that act as ACP servers
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acp_stdio_launch_command: Option<AcpLaunchCommand>,
}

/// Agent catalog containing available agents with metadata
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AgentCatalog {
    /// Available agents with their metadata
    pub agents: Vec<AgentMetadata>,
    /// Last updated timestamp (Unix timestamp)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_updated: Option<i64>,
    /// Source of the catalog (e.g., "local", "remote", "merged")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

impl AgentMetadata {
    /// Create an AgentChoice from this metadata with default settings
    pub fn to_agent_choice(&self) -> AgentChoice {
        AgentChoice {
            agent: self.agent.clone(),
            model: self.default_model.clone(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: Some(self.display_name.clone()),
            acp_stdio_launch_command: self.acp_stdio_launch_command.clone(),
            // A catalog entry describes what an agent IS; a tier is what a
            // USER decided it answers to on one task. There is nothing here to
            // derive it from, and inventing one would make the catalog a second
            // place tiers are defined.
            tier: None,
        }
    }

    /// Check if this agent matches the given software and version
    pub fn matches(&self, software: &AgentSoftware, version: &str) -> bool {
        self.agent.software == *software && self.agent.version == version
    }

    /// Get all supported model identifiers for this agent
    pub fn supported_models(&self) -> &[String] {
        &self.capabilities.supported_models
    }

    /// Check if this experimental agent is enabled by the given experimental features
    pub fn is_enabled_by_features(&self, enabled_features: &[ExperimentalFeature]) -> bool {
        if !self.experimental {
            return true; // Non-experimental agents are always enabled
        }

        // Map agent software to experimental feature
        let required_feature = match self.agent.software {
            AgentSoftware::CursorCli | AgentSoftware::Cursor => {
                Some(ExperimentalFeature::CursorCli)
            }
            AgentSoftware::Goose => Some(ExperimentalFeature::Goose),
            _ => None, // Non-experimental agents
        };

        required_feature.is_some_and(|feature| enabled_features.contains(&feature))
    }
}

/// Typed representation of an ACP stdio launch command (binary plus args)
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AcpLaunchCommand {
    /// Executable to launch (e.g., `opencode` or `/usr/bin/goose`)
    #[cfg_attr(feature = "utoipa", schema(value_type = String))]
    pub binary: PathBuf,
    /// Arguments passed to the executable (e.g., `["acp"]`)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
}

impl AcpLaunchCommand {
    /// Parse a shell-style command string into an `AcpLaunchCommand`.
    ///
    /// This uses `shell-words` for basic tokenization so callers can pass
    /// full commands such as `mock-agent --scenario foo.yaml` or
    /// `opencode-local acp`.
    ///
    /// On Windows, a custom splitter is used that preserves backslashes in
    /// file paths instead of treating them as POSIX escape characters.
    pub fn from_command_string(cmd: &str) -> Result<Self, String> {
        #[cfg(windows)]
        let mut parts = Self::split_windows_cmd(cmd)?;
        #[cfg(not(windows))]
        let mut parts = shell_words::split(cmd)
            .map_err(|e| format!("failed to parse ACP command \"{cmd}\": {e}"))?;

        let binary = parts
            .first()
            .cloned()
            .ok_or_else(|| "ACP command must not be empty".to_string())?;

        // Remove the binary from the args list
        parts.remove(0);

        Ok(Self {
            binary: PathBuf::from(binary),
            args: parts,
        })
    }

    /// Split a command string for Windows, preserving backslashes in paths.
    ///
    /// Unlike `shell_words::split()`, this does NOT treat `\` as an escape
    /// character. It handles both single-quoted and double-quoted arguments
    /// while keeping backslash path separators intact.
    #[cfg(windows)]
    fn split_windows_cmd(cmd: &str) -> Result<Vec<String>, String> {
        let mut result = Vec::new();
        let mut current = String::new();
        let mut token_started = false;
        let mut in_double_quotes = false;
        let mut in_single_quotes = false;

        for ch in cmd.chars() {
            match ch {
                '"' if !in_single_quotes => {
                    in_double_quotes = !in_double_quotes;
                    token_started = true;
                }
                '\'' if !in_double_quotes => {
                    in_single_quotes = !in_single_quotes;
                    token_started = true;
                }
                ' ' | '\t' if !in_double_quotes && !in_single_quotes => {
                    if token_started {
                        result.push(std::mem::take(&mut current));
                        token_started = false;
                    }
                }
                _ => {
                    current.push(ch);
                    token_started = true;
                }
            }
        }

        if in_double_quotes || in_single_quotes {
            return Err(format!("Unclosed quote in command string: \"{cmd}\""));
        }

        if token_started {
            result.push(current);
        }

        Ok(result)
    }

    /// Render the launch command without losing argument boundaries.
    ///
    /// Tokens that contain shell separators are single-quoted. Embedded
    /// single quotes use adjacent single- and double-quoted fragments, a
    /// representation accepted by both `shell_words::split` and the Windows
    /// parser above.
    pub fn to_command_string(&self) -> String {
        std::iter::once(self.binary.to_string_lossy().to_string())
            .chain(self.args.iter().cloned())
            .map(|token| Self::quote_command_token(&token))
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn quote_command_token(token: &str) -> String {
        if !token.is_empty()
            && !token.chars().any(|ch| ch.is_whitespace() || matches!(ch, '\'' | '"' | '\\'))
        {
            return token.to_string();
        }

        format!("'{}'", token.replace('\'', "'\"'\"'"))
    }
}

impl AgentCatalog {
    /// Create an empty catalog
    pub fn empty() -> Self {
        Self {
            agents: Vec::new(),
            last_updated: None,
            source: None,
        }
    }

    /// Find an agent by software and version
    pub fn find_agent(&self, software: &AgentSoftware, version: &str) -> Option<&AgentMetadata> {
        self.agents.iter().find(|agent| agent.matches(software, version))
    }

    /// Get all non-experimental agents
    pub fn stable_agents(&self) -> Vec<&AgentMetadata> {
        self.agents.iter().filter(|agent| !agent.experimental).collect()
    }

    /// Get all experimental agents
    pub fn experimental_agents(&self) -> Vec<&AgentMetadata> {
        self.agents.iter().filter(|agent| agent.experimental).collect()
    }

    /// Merge two catalogs, with later catalogs taking precedence
    pub fn merge(self, other: Self) -> Self {
        // Create a map of existing agents by key (software + version)
        let mut agent_map: std::collections::HashMap<(AgentSoftware, String), AgentMetadata> = self
            .agents
            .into_iter()
            .map(|agent| ((agent.agent.software, agent.agent.version.clone()), agent))
            .collect();

        // Add/override with agents from the other catalog
        for agent in other.agents {
            agent_map.insert((agent.agent.software, agent.agent.version.clone()), agent);
        }

        Self {
            agents: agent_map.into_values().collect(),
            last_updated: Some(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_secs() as i64,
            ),
            source: Some("merged".to_string()),
        }
    }

    /// Filter agents based on experimental flag
    pub fn filter_by_experimental(&self, include_experimental: bool) -> Self {
        Self {
            agents: if include_experimental {
                self.agents.clone()
            } else {
                self.agents.iter().filter(|agent| !agent.experimental).cloned().collect()
            },
            last_updated: self.last_updated,
            source: self.source.clone(),
        }
    }

    /// Filter agents based on enabled experimental features
    pub fn filter_by_experimental_features(
        &self,
        enabled_features: &[ExperimentalFeature],
    ) -> Self {
        Self {
            agents: self
                .agents
                .iter()
                .filter(|agent| {
                    !agent.experimental || agent.is_enabled_by_features(enabled_features)
                })
                .cloned()
                .collect(),
            last_updated: self.last_updated,
            source: self.source.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only an agent whose interrupt is known gets keys: Escape for Claude
    /// Code and Codex ("Esc to interrupt"); every other agent, the generic
    /// ACP one included, gets none (`specs/REST-Service/API.md` § Interrupt
    /// the Current Turn).
    ///
    /// @tag ah-domain-types agents
    /// @spec specs/REST-Service/API.md#interrupt-the-current-turn
    #[test]
    fn only_agents_with_a_known_interrupt_have_interrupt_keys() {
        assert_eq!(AgentSoftware::Claude.interrupt_keys(), Some(&b"\x1b"[..]));
        assert_eq!(AgentSoftware::Codex.interrupt_keys(), Some(&b"\x1b"[..]));
        for none in [
            AgentSoftware::Acp,
            AgentSoftware::Gemini,
            AgentSoftware::Copilot,
        ] {
            assert_eq!(none.interrupt_keys(), None, "{none:?}");
        }
    }

    #[test]
    fn acp_launch_command_string_round_trips_all_argument_boundaries() {
        let log_path = std::env::temp_dir().join(format!(
            "ah-domain-acp-command-roundtrip-{}.log",
            std::process::id()
        ));
        let original = AcpLaunchCommand {
            binary: PathBuf::from("/tmp/agent harbor/bin/agent"),
            args: vec![
                "--config".to_string(),
                "model_providers.agent_harbor={ name = \"Agent Harbor\" }".to_string(),
                r"C:\Users\agent\config.toml".to_string(),
                "single'quote".to_string(),
                String::new(),
            ],
        };

        let rendered = original.to_command_string();
        let parsed = AcpLaunchCommand::from_command_string(&rendered)
            .expect("serialized ACP command should parse");
        std::fs::write(
            &log_path,
            format!("rendered: {rendered}\nparsed: {parsed:#?}\n"),
        )
        .expect("test log should be written");

        assert_eq!(parsed, original, "see {}", log_path.display());
    }

    #[test]
    fn short_display_name_shortens_only_claude() {
        // Claude shortens for compact UI chrome (session-viewer switch label).
        assert_eq!(AgentSoftware::Claude.display_name(), "Claude Code");
        assert_eq!(AgentSoftware::Claude.short_display_name(), "Claude");

        // Every other variant's short name is identical to its display name
        // (safe superset — only Claude differs today).
        for agent in AgentSoftware::all() {
            if *agent == AgentSoftware::Claude {
                continue;
            }
            assert_eq!(
                agent.short_display_name(),
                agent.display_name(),
                "short_display_name must equal display_name for {agent:?}"
            );
        }
    }

    #[test]
    fn credential_switching_capabilities_are_versioned_and_agent_specific() {
        let claude = AgentSoftware::Claude.credential_switching_capability();
        assert_eq!(
            claude.preferred_strategy,
            CredentialSwitchStrategy::DynamicCredentialHelper
        );
        assert_eq!(
            claude.subscription_strategy,
            CredentialSwitchStrategy::DynamicCredentialHelper
        );
        assert_eq!(
            claude.fallback_strategy,
            Some(CredentialSwitchStrategy::ProxySideAuth)
        );
        assert_eq!(
            claude.reload_behavior,
            CredentialReloadBehavior::DynamicAfterOneStaleRetry
        );
        assert_eq!(
            claude.billing_model,
            CredentialBillingModel::SubscriptionPreferred
        );
        assert_eq!(
            claude.subscription_protocol,
            SubscriptionCredentialProtocol::VerifiedClaudeCodeOAuthBearer
        );
        assert_eq!(claude.verified_version, "Claude Code 2.1.137");

        let codex = AgentSoftware::Codex.credential_switching_capability();
        assert_eq!(
            codex.preferred_strategy,
            CredentialSwitchStrategy::ProxySideAuth
        );
        assert_eq!(
            codex.subscription_strategy,
            CredentialSwitchStrategy::ProxySideAuth
        );
        assert_eq!(
            codex.proxy_auth_scheme,
            ProxyCredentialAuthScheme::OpenAiCompatibleBearer
        );
        assert_eq!(
            codex.subscription_protocol,
            SubscriptionCredentialProtocol::VerifiedCodexChatGptBackend
        );
        assert!(codex.source_available);

        let opencode = AgentSoftware::Opencode.credential_switching_capability();
        assert_eq!(
            opencode.proxy_auth_scheme,
            ProxyCredentialAuthScheme::ProviderNativeApiKey
        );
        assert_eq!(
            opencode.billing_model,
            CredentialBillingModel::MeteredApiKey
        );
        assert_eq!(
            opencode.subscription_protocol,
            SubscriptionCredentialProtocol::NotApplicable
        );
        assert_eq!(
            opencode.subscription_strategy,
            CredentialSwitchStrategy::FailClosed
        );

        let gemini = AgentSoftware::Gemini.credential_switching_capability();
        assert_eq!(
            gemini.subscription_protocol,
            SubscriptionCredentialProtocol::UnverifiedGoogleCodeAssistOAuth
        );
        assert_eq!(
            gemini.subscription_strategy,
            CredentialSwitchStrategy::FailClosed
        );

        let cursor = AgentSoftware::CursorCli.credential_switching_capability();
        assert!(cursor.requires_fixed_version_impersonation);
        assert!(!cursor.source_available);
        assert_eq!(
            cursor.subscription_strategy,
            CredentialSwitchStrategy::ProxySideAuth
        );
        assert_eq!(
            cursor.billing_model,
            CredentialBillingModel::SubscriptionPreferred
        );
        assert_eq!(
            cursor.subscription_protocol,
            SubscriptionCredentialProtocol::FixedVersionCursorBearer
        );

        let copilot = AgentSoftware::Copilot.credential_switching_capability();
        assert_eq!(
            copilot.subscription_strategy,
            CredentialSwitchStrategy::ProxySideAuth
        );
        assert_eq!(
            copilot.subscription_protocol,
            SubscriptionCredentialProtocol::FixedVersionGitHubCopilotBearer
        );
    }

    /// Goose's hosts (decision Q53).
    const GOOSE_HOSTS: [&str; 6] = [
        "api.openai.com",
        "api.anthropic.com",
        "generativelanguage.googleapis.com",
        "api.x.ai",
        "openrouter.ai",
        "chatgpt.com",
    ];

    fn host_names(hosts: &[ProviderHost]) -> Vec<&'static str> {
        hosts.iter().map(|h| h.host).collect()
    }

    fn prod_host_names(model: &ProviderModel) -> Vec<&'static str> {
        model.production_redirect_hosts().map(|h| h.host).collect()
    }

    #[test]
    fn provider_model_hosted_subscription_host_sets() {
        // The canonical connect-redirect superset per agent (test-matrix view).
        assert_eq!(
            host_names(AgentSoftware::Claude.provider_model().connect_redirect_hosts()),
            vec!["api.anthropic.com"]
        );
        assert_eq!(
            host_names(AgentSoftware::Codex.provider_model().connect_redirect_hosts()),
            vec!["api.openai.com", "chatgpt.com"]
        );
        assert_eq!(
            host_names(AgentSoftware::CloudCodex.provider_model().connect_redirect_hosts()),
            vec!["api.openai.com", "chatgpt.com"]
        );
        assert_eq!(
            host_names(AgentSoftware::CursorCli.provider_model().connect_redirect_hosts()),
            vec!["api2.cursor.sh"]
        );
        assert_eq!(
            host_names(AgentSoftware::Gemini.provider_model().connect_redirect_hosts()),
            vec![
                "cloudcode-pa.googleapis.com",
                "generativelanguage.googleapis.com"
            ]
        );
        assert_eq!(
            host_names(AgentSoftware::Opencode.provider_model().connect_redirect_hosts()),
            vec![
                "opencode.ai",
                "api.openai.com",
                "api.anthropic.com",
                "chatgpt.com",
                "api.x.ai",
                "api.githubcopilot.com"
            ]
        );
        assert_eq!(
            host_names(AgentSoftware::Qwen.provider_model().connect_redirect_hosts()),
            vec![
                "coding.dashscope.aliyuncs.com",
                "coding-intl.dashscope.aliyuncs.com",
                "dashscope.aliyuncs.com",
                "dashscope-intl.aliyuncs.com",
                "dashscope-us.aliyuncs.com",
                "api.openai.com",
            ]
        );
        assert_eq!(
            host_names(AgentSoftware::Goose.provider_model().connect_redirect_hosts()),
            GOOSE_HOSTS
        );
        assert_eq!(
            host_names(AgentSoftware::Grok.provider_model().connect_redirect_hosts()),
            vec!["cli-chat-proxy.grok.com", "api.x.ai", "auth.x.ai"]
        );
        assert_eq!(
            host_names(AgentSoftware::Amp.provider_model().connect_redirect_hosts()),
            vec!["ampcode.com"]
        );
        assert_eq!(
            host_names(AgentSoftware::Muse.provider_model().connect_redirect_hosts()),
            vec!["api.meta.ai", "auth.meta.com"]
        );
        assert_eq!(
            host_names(AgentSoftware::Zcode.provider_model().connect_redirect_hosts()),
            vec!["api.z.ai", "open.bigmodel.cn", "zcode.z.ai", "chat.z.ai"]
        );
        assert_eq!(
            host_names(AgentSoftware::MinimaxCode.provider_model().connect_redirect_hosts()),
            vec!["api.minimax.io", "api.minimaxi.com"]
        );
        assert_eq!(
            host_names(AgentSoftware::Copilot.provider_model().connect_redirect_hosts()),
            vec![
                "api.githubcopilot.com",
                "api.individual.githubcopilot.com",
                "api.business.githubcopilot.com",
                "api.enterprise.githubcopilot.com",
                "api.openai.com"
            ]
        );
        assert_eq!(
            host_names(AgentSoftware::AntiGravity.provider_model().connect_redirect_hosts()),
            vec![
                "cloudcode-pa.googleapis.com",
                "daily-cloudcode-pa.googleapis.com",
                "businessaicode.googleapis.com",
                "aicode.googleapis.com",
                "antigravity-unleash.goog",
                "oauth2.googleapis.com",
                "www.googleapis.com",
            ]
        );
    }

    #[test]
    fn provider_model_bring_your_own_endpoint_agents_have_no_hosts() {
        // Crush is the archetypal bring-your-own-endpoint client (no vendor host).
        // It is not yet a first-class AgentSoftware variant; the internal ACP
        // bridge and cloud browser-automation adapters carry the same model.
        for agent in [
            AgentSoftware::Acp,
            AgentSoftware::CloudCopilot,
            AgentSoftware::CloudCursor,
            AgentSoftware::CloudJules,
        ] {
            let model = agent.provider_model();
            assert_eq!(model, ProviderModel::BringYourOwnEndpoint, "{agent:?}");
            assert!(!model.has_hosted_subscription(), "{agent:?}");
            assert!(model.connect_redirect_hosts().is_empty(), "{agent:?}");
            assert_eq!(prod_host_names(&model), Vec::<&str>::new(), "{agent:?}");
        }
    }

    #[test]
    fn provider_model_production_redirect_hosts_match_launcher_defaults() {
        // The `Production`-scoped subset must reproduce the exact host membership
        // of `ah_cli::agent_launchers::request_capture_default_routes` — no
        // behavior change for hosted-subscription agents.
        assert_eq!(
            prod_host_names(&AgentSoftware::Claude.provider_model()),
            vec!["api.anthropic.com"]
        );
        assert_eq!(
            prod_host_names(&AgentSoftware::Codex.provider_model()),
            vec!["api.openai.com", "chatgpt.com"]
        );
        assert_eq!(
            prod_host_names(&AgentSoftware::CloudCodex.provider_model()),
            vec!["api.openai.com", "chatgpt.com"]
        );
        assert_eq!(
            prod_host_names(&AgentSoftware::CursorCli.provider_model()),
            vec!["api2.cursor.sh"]
        );
        assert_eq!(
            prod_host_names(&AgentSoftware::Gemini.provider_model()),
            vec![
                "cloudcode-pa.googleapis.com",
                "generativelanguage.googleapis.com"
            ]
        );
        assert_eq!(
            prod_host_names(&AgentSoftware::Opencode.provider_model()),
            vec![
                "opencode.ai",
                "api.openai.com",
                "api.anthropic.com",
                "chatgpt.com",
                "api.x.ai",
                "api.githubcopilot.com"
            ]
        );
        // G9 (decisions Q53, Q54): Qwen Code's DashScope endpoints and
        // Goose's API-key providers are production hosts.
        assert_eq!(
            prod_host_names(&AgentSoftware::Qwen.provider_model()),
            vec![
                "coding.dashscope.aliyuncs.com",
                "coding-intl.dashscope.aliyuncs.com",
                "dashscope.aliyuncs.com",
                "dashscope-intl.aliyuncs.com",
                "dashscope-us.aliyuncs.com",
                "api.openai.com",
            ]
        );
        assert_eq!(
            prod_host_names(&AgentSoftware::Goose.provider_model()),
            GOOSE_HOSTS
        );
        assert_eq!(
            prod_host_names(&AgentSoftware::Grok.provider_model()),
            vec!["cli-chat-proxy.grok.com", "api.x.ai", "auth.x.ai"]
        );
        // Amp's HTTP API (G6); Copilot's model API (G9, decision Q55).
        assert_eq!(
            prod_host_names(&AgentSoftware::Amp.provider_model()),
            vec!["ampcode.com"]
        );
        // Muse is not connect-redirected in production until its campaign's M9.
        assert_eq!(
            prod_host_names(&AgentSoftware::Muse.provider_model()),
            Vec::<&str>::new()
        );
        // ZCode is not connect-redirected in production until its campaign's M17.
        assert_eq!(
            prod_host_names(&AgentSoftware::Zcode.provider_model()),
            Vec::<&str>::new()
        );
        // MiniMax Code is not connect-redirected in production until its M17.
        assert_eq!(
            prod_host_names(&AgentSoftware::MinimaxCode.provider_model()),
            Vec::<&str>::new()
        );
        assert_eq!(
            prod_host_names(&AgentSoftware::Copilot.provider_model()),
            vec![
                "api.githubcopilot.com",
                "api.individual.githubcopilot.com",
                "api.business.githubcopilot.com",
                "api.enterprise.githubcopilot.com"
            ]
        );
        assert_eq!(
            prod_host_names(&AgentSoftware::AntiGravity.provider_model()),
            vec![
                "cloudcode-pa.googleapis.com",
                "daily-cloudcode-pa.googleapis.com",
                "businessaicode.googleapis.com",
                "aicode.googleapis.com",
                "antigravity-unleash.goog",
                "oauth2.googleapis.com",
                "www.googleapis.com",
            ]
        );
    }

    #[test]
    fn provider_model_grok_oauth_host_is_forward_only() {
        let grok = AgentSoftware::Grok.provider_model();
        let auth = grok
            .connect_redirect_hosts()
            .iter()
            .find(|h| h.host == "auth.x.ai")
            .expect("grok exposes auth.x.ai");
        assert!(auth.forward_only, "auth.x.ai must be forward-only");
        // Inference hosts are backend-serviced.
        for host in ["cli-chat-proxy.grok.com", "api.x.ai"] {
            let h = grok
                .connect_redirect_hosts()
                .iter()
                .find(|h| h.host == host)
                .expect("inference host present");
            assert!(!h.forward_only, "{host} must be backend-serviced");
        }
    }

    #[test]
    fn remote_proxy_intercept_hosts_is_sorted_union_of_backend_serviced_production_hosts() {
        // The token endpoint hosts of held logins are intercepted as well
        // (`specs/Remote-LLM-Proxy.md`, decision Q26), and nothing else is
        // added to the provider hosts.
        let all = super::remote_proxy_intercept_hosts();
        let mut expected_all = super::remote_proxy_provider_hosts();
        expected_all.extend(super::REMOTE_PROXY_AUTH_HOSTS);
        expected_all.extend(super::REMOTE_PROXY_IDENTITY_HOSTS);
        expected_all.sort_unstable();
        assert_eq!(all, expected_all);
        let hosts = super::remote_proxy_provider_hosts();
        // Pinned so a change to any per-agent host table shows up here as an
        // explicit decision about what the remote proxy's CA may impersonate.
        assert_eq!(
            hosts,
            vec![
                // agy's cloud Remote Agents (RLP-AREQ9); an optional CA host.
                "aicode.googleapis.com",
                // Amp's HTTP API (G6); session-scoped and an optional CA
                // host.
                "ampcode.com",
                "api.anthropic.com",
                // OpenCode's Copilot login (G5); session-scoped and an
                // optional CA host.
                "api.githubcopilot.com",
                "api.openai.com",
                "api.x.ai",
                "api2.cursor.sh",
                "businessaicode.googleapis.com",
                "chatgpt.com",
                "cli-chat-proxy.grok.com",
                "cloudcode-pa.googleapis.com",
                // Qwen Code's DashScope endpoints (G9, decision Q54);
                // session-scoped and optional CA hosts.
                "coding-intl.dashscope.aliyuncs.com",
                "coding.dashscope.aliyuncs.com",
                "daily-cloudcode-pa.googleapis.com",
                "dashscope-intl.aliyuncs.com",
                "dashscope-us.aliyuncs.com",
                "dashscope.aliyuncs.com",
                "generativelanguage.googleapis.com",
                "opencode.ai",
                // Goose's OpenRouter key (G9, decision Q53); session-scoped
                // and an optional CA host.
                "openrouter.ai",
            ]
        );
        let mut sorted = hosts.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(hosts, sorted, "result must be sorted and deduplicated");

        // A host is intercepted iff some agent routes it in production as a
        // backend-serviced (not forward-only) host.
        let backend_serviced_in_production = |host: &str| {
            AgentSoftware::all().iter().any(|agent| {
                agent
                    .provider_model()
                    .production_redirect_hosts()
                    .any(|h| h.host == host && !h.forward_only)
            })
        };
        for agent in AgentSoftware::all() {
            for provider_host in agent.provider_model().connect_redirect_hosts() {
                assert_eq!(
                    hosts.contains(&provider_host.host),
                    backend_serviced_in_production(provider_host.host),
                    "{agent:?} host {}",
                    provider_host.host
                );
            }
        }
        // Auth and identity hosts are intercepted (above) but are not
        // provider hosts.
        for excluded in [
            "auth.x.ai",
            "oauth2.googleapis.com",
            "www.googleapis.com",
            "authapi.ampcode.com",
            "static.ampcode.com",
            "platform.claude.com",
        ] {
            assert!(
                !hosts.contains(&excluded),
                "{excluded} must not be a provider host"
            );
        }
        assert!(all.contains(&"oauth2.googleapis.com"));
        assert!(all.contains(&"www.googleapis.com"));
        assert!(
            !all.contains(&"play.googleapis.com"),
            "telemetry is never intercepted"
        );
    }

    /// Decision Q113: agy's Unleash host is routed under a second, narrowly
    /// scoped CA, not folded into the fleet CA's own permitted set, and the
    /// two host sets never overlap (so a host's CA is never ambiguous).
    #[test]
    fn remote_proxy_intercept_hosts_and_second_ca_hosts_are_disjoint() {
        let fleet = super::remote_proxy_intercept_hosts();
        let second: Vec<&str> = super::remote_proxy_second_ca_hosts().collect();
        assert_eq!(
            second,
            vec![super::REMOTE_PROXY_AGY_UNLEASH_HOST],
            "the second-CA host set is exactly agy's Unleash host"
        );
        assert_eq!(
            super::REMOTE_PROXY_AGY_UNLEASH_HOST,
            "antigravity-unleash.goog"
        );
        for host in &second {
            assert!(
                !fleet.contains(host),
                "{host} must not also be a fleet-CA (intercepted) host"
            );
            assert!(
                !super::remote_proxy_optional_ca_hosts().any(|h| h == *host),
                "{host} must not be an optional fleet-CA host either"
            );
        }

        let all = super::remote_proxy_all_routed_hosts();
        let mut expected: Vec<&str> = fleet.iter().copied().chain(second.iter().copied()).collect();
        expected.sort_unstable();
        expected.dedup();
        assert_eq!(all, expected);
        for host in &second {
            assert!(all.contains(host), "{host} is routed");
        }
        let mut sorted = all.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(all, sorted, "result must be sorted and deduplicated");
    }

    /// RLP-AREQ9: agy's cloud Remote Agents host is a backend-serviced agy
    /// host, intercepted (so the CA's name constraints cover it), an
    /// optional CA host (a CA from before RLP-AREQ9 keeps serving agy's Cloud
    /// Code hosts), and relayed for every session like the Cloud Code hosts.
    #[test]
    fn remote_proxy_intercept_hosts_includes_aicode_googleapis_com() {
        let aicode = super::REMOTE_PROXY_AGY_AICODE_HOST;
        assert_eq!(aicode, "aicode.googleapis.com");
        for agent in [AgentSoftware::AntiGravity, AgentSoftware::Antigravity] {
            let host = agent
                .provider_model()
                .production_redirect_hosts()
                .find(|provider_host| provider_host.host == aicode)
                .expect("agy routes aicode.googleapis.com in production");
            assert!(
                !host.forward_only,
                "{agent:?}: {aicode} is backend-serviced"
            );
        }
        assert!(super::remote_proxy_provider_hosts().contains(&aicode));
        assert!(super::remote_proxy_intercept_hosts().contains(&aicode));
        assert!(super::remote_proxy_optional_ca_hosts().any(|host| host == aicode));
        assert!(!super::REMOTE_PROXY_SESSION_SCOPED_HOSTS.contains(&aicode));
        let none: [&str; 0] = [];
        assert!(super::remote_proxy_relay_hosts(&none).contains(&aicode));
        assert!(!super::remote_proxy_second_ca_hosts().any(|host| host == aicode));
        // Negative control: no other agent routes it.
        for agent in AgentSoftware::all() {
            if matches!(
                agent,
                AgentSoftware::AntiGravity | AgentSoftware::Antigravity
            ) {
                continue;
            }
            assert!(
                !agent.provider_model().connect_redirect_hosts().iter().any(|h| h.host == aicode),
                "{agent:?} must not route {aicode}"
            );
        }
    }

    /// Decision Q32: Google's OAuth and API hosts reach the proxy only for a
    /// session whose placeholder needs them; every other session's processes
    /// keep reaching them directly with the device's own credentials.
    #[test]
    fn remote_proxy_relay_hosts_scope_the_google_hosts_to_the_sessions_that_need_them() {
        let all = super::remote_proxy_intercept_hosts();
        for scoped in super::REMOTE_PROXY_SESSION_SCOPED_HOSTS {
            assert!(all.contains(&scoped), "{scoped} is intercepted when needed");
        }
        let none: [&str; 0] = [];
        let unscoped = super::remote_proxy_relay_hosts(&none);
        let mut expected: Vec<&str> = all
            .iter()
            .copied()
            .filter(|host| !super::REMOTE_PROXY_SESSION_SCOPED_HOSTS.contains(host))
            .collect();
        expected.sort_unstable();
        assert_eq!(unscoped, expected);
        assert!(!unscoped.contains(&"www.googleapis.com"));
        assert!(!unscoped.contains(&"oauth2.googleapis.com"));
        // The rotating logins' token endpoints stay intercepted for every
        // session (decision Q26).
        assert!(unscoped.contains(&"auth.openai.com"));
        assert!(unscoped.contains(&"auth.x.ai"));
        assert!(unscoped.contains(&"cloudcode-pa.googleapis.com"));

        let agy =
            super::remote_proxy_relay_hosts(&[" OAuth2.googleapis.com", "www.googleapis.com"]);
        let all_but_copilot_and_amp: Vec<&str> = all
            .iter()
            .copied()
            .filter(|host| {
                !super::REMOTE_PROXY_SESSION_SCOPED_HOSTS.contains(host)
                    || ["oauth2.googleapis.com", "www.googleapis.com"].contains(host)
            })
            .collect();
        assert_eq!(agy, all_but_copilot_and_amp);
        // Amp's hosts (G6): forwarded for amp sessions only.
        assert!(!unscoped.contains(&super::REMOTE_PROXY_AMP_HOST));
        assert!(!unscoped.contains(&super::REMOTE_PROXY_AMP_AUTH_HOST));
        let amp = super::remote_proxy_relay_hosts(&[
            super::REMOTE_PROXY_AMP_HOST,
            super::REMOTE_PROXY_AMP_AUTH_HOST,
        ]);
        assert!(amp.contains(&super::REMOTE_PROXY_AMP_HOST));
        assert!(amp.contains(&super::REMOTE_PROXY_AMP_AUTH_HOST));
        assert!(!amp.contains(&super::REMOTE_PROXY_GITHUB_COPILOT_HOST));
        // Claude Code's token host (G2, Q40): forwarded for sessions on a
        // held Claude login only.
        assert!(!unscoped.contains(&super::REMOTE_PROXY_CLAUDE_AUTH_HOST));
        assert!(all.contains(&super::REMOTE_PROXY_CLAUDE_AUTH_HOST));
        let claude = super::remote_proxy_relay_hosts(&[super::REMOTE_PROXY_CLAUDE_AUTH_HOST]);
        assert!(claude.contains(&super::REMOTE_PROXY_CLAUDE_AUTH_HOST));
        assert!(claude.contains(&"api.anthropic.com"));
        assert!(!claude.contains(&super::REMOTE_PROXY_AMP_HOST));
        // OpenCode's Copilot login (G5): Copilot's API is forwarded for its
        // sessions only.
        assert!(!unscoped.contains(&super::REMOTE_PROXY_GITHUB_COPILOT_HOST));
        let copilot = super::remote_proxy_relay_hosts(&[super::REMOTE_PROXY_GITHUB_COPILOT_HOST]);
        assert!(copilot.contains(&super::REMOTE_PROXY_GITHUB_COPILOT_HOST));
        assert!(!copilot.contains(&"www.googleapis.com"));
        // G9 (decisions Q53, Q54): OpenRouter and the DashScope hosts are
        // forwarded only for the session whose account names them, one
        // endpoint at a time.
        assert!(!unscoped.contains(&super::REMOTE_PROXY_OPENROUTER_HOST));
        for host in super::REMOTE_PROXY_DASHSCOPE_HOSTS {
            assert!(!unscoped.contains(&host), "{host}");
            assert!(all.contains(&host), "{host}");
        }
        let qwen = super::remote_proxy_relay_hosts(&["dashscope-intl.aliyuncs.com"]);
        assert!(qwen.contains(&"dashscope-intl.aliyuncs.com"));
        assert!(!qwen.contains(&"dashscope.aliyuncs.com"));
        assert!(!qwen.contains(&super::REMOTE_PROXY_OPENROUTER_HOST));
        let openrouter = super::remote_proxy_relay_hosts(&[super::REMOTE_PROXY_OPENROUTER_HOST]);
        assert!(openrouter.contains(&super::REMOTE_PROXY_OPENROUTER_HOST));
        // A name outside the intercepted set never widens the relay's set.
        assert_eq!(
            super::remote_proxy_relay_hosts(&["example.com", "storage.googleapis.com"]),
            expected
        );
    }

    #[test]
    fn provider_model_antigravity_auth_hosts_are_forward_only() {
        let antigravity = AgentSoftware::AntiGravity.provider_model();
        for host in [
            "antigravity-unleash.goog",
            "oauth2.googleapis.com",
            "www.googleapis.com",
        ] {
            let provider_host = antigravity
                .connect_redirect_hosts()
                .iter()
                .find(|provider_host| provider_host.host == host)
                .expect("AntiGravity auth host present");
            assert!(provider_host.forward_only, "{host} must be forward-only");
        }
        for host in [
            "cloudcode-pa.googleapis.com",
            "daily-cloudcode-pa.googleapis.com",
            "businessaicode.googleapis.com",
            "aicode.googleapis.com",
        ] {
            let provider_host = antigravity
                .connect_redirect_hosts()
                .iter()
                .find(|provider_host| provider_host.host == host)
                .expect("AntiGravity inference host present");
            assert!(
                !provider_host.forward_only,
                "{host} must be backend-serviced"
            );
        }
    }

    #[test]
    fn acp_capable_variants_match_the_capability_predicate() {
        for agent in AgentSoftware::all() {
            assert_eq!(
                AgentSoftware::acp_capable_variants().contains(agent),
                agent.supports_acp(),
                "ACP registry drifted for {agent:?}"
            );
        }
    }

    #[cfg(feature = "clap")]
    #[test]
    fn antigravity_clap_name_matches_canonical_cli_argument() {
        use clap::ValueEnum;

        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-domain-types/agent");
        std::fs::create_dir_all(&log_dir).expect("create AgentSoftware test log directory");
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock before epoch")
            .as_nanos();
        let log_path = log_dir.join(format!(
            "antigravity-clap-name-{}-{nonce}.log",
            std::process::id()
        ));
        std::fs::write(
            &log_path,
            format!(
                "canonical={} alias=anti-gravity\n",
                AgentSoftware::AntiGravity.cli_arg()
            ),
        )
        .expect("write AgentSoftware test log");

        assert_eq!(
            AgentSoftware::from_str(AgentSoftware::AntiGravity.cli_arg(), false),
            Ok(AgentSoftware::AntiGravity),
            "canonical AgentSoftware::cli_arg must parse through clap; log={}",
            log_path.display()
        );
        assert_eq!(
            AgentSoftware::from_str("anti-gravity", false),
            Ok(AgentSoftware::AntiGravity),
            "legacy CLI spelling must remain compatible; log={}",
            log_path.display()
        );
    }

    #[test]
    fn deserialize_agent_choice_native_format() {
        let json = r#"{
            "agent": { "software": "Opencode", "version": "latest" },
            "model": "sonnet",
            "count": 2
        }"#;

        let choice: AgentChoice = serde_json::from_str(json).unwrap();
        assert_eq!(choice.agent.software, AgentSoftware::Opencode);
        assert_eq!(choice.agent.version, "latest");
        assert_eq!(choice.model, "sonnet");
        assert_eq!(choice.count, 2);
    }

    #[test]
    fn deserialize_agent_choice_native_format_defaults() {
        let json = r#"{
            "agent": { "software": "Claude" },
            "model": "opus"
        }"#;

        let choice: AgentChoice = serde_json::from_str(json).unwrap();
        assert_eq!(choice.agent.software, AgentSoftware::Claude);
        assert_eq!(choice.agent.version, "latest");
        assert_eq!(choice.model, "opus");
        assert_eq!(choice.count, 1);
    }

    #[test]
    fn deserialize_agent_choice_typescript_format() {
        let json = r#"{
            "type": "opencode",
            "version": "latest",
            "settings": { "model": "sonnet" }
        }"#;

        let choice: AgentChoice = serde_json::from_str(json).unwrap();
        assert_eq!(choice.agent.software, AgentSoftware::Opencode);
        assert_eq!(choice.agent.version, "latest");
        assert_eq!(choice.model, "sonnet");
        assert_eq!(choice.count, 1);
        // "model" should be extracted from settings, not left in
        assert!(!choice.settings.contains_key("model"));
    }

    #[test]
    fn deserialize_agent_choice_typescript_format_with_extra_settings() {
        let json = r#"{
            "type": "claude",
            "version": "1.0.0",
            "settings": { "model": "opus", "temperature": 0.5 }
        }"#;

        let choice: AgentChoice = serde_json::from_str(json).unwrap();
        assert_eq!(choice.agent.software, AgentSoftware::Claude);
        assert_eq!(choice.agent.version, "1.0.0");
        assert_eq!(choice.model, "opus");
        assert!(choice.settings.contains_key("temperature"));
        assert!(!choice.settings.contains_key("model"));
    }

    #[test]
    fn deserialize_agent_choice_typescript_format_case_insensitive() {
        // TS client might send "OpenCode" or "OPENCODE" or "opencode"
        for type_val in &["opencode", "OpenCode", "OPENCODE"] {
            let json = format!(
                r#"{{ "type": "{}", "settings": {{ "model": "sonnet" }} }}"#,
                type_val
            );
            let choice: AgentChoice = serde_json::from_str(&json).unwrap();
            assert_eq!(choice.agent.software, AgentSoftware::Opencode);
        }
    }

    #[test]
    fn deserialize_agent_choice_typescript_format_no_settings() {
        let json = r#"{ "type": "codex" }"#;

        let choice: AgentChoice = serde_json::from_str(json).unwrap();
        assert_eq!(choice.agent.software, AgentSoftware::Codex);
        assert_eq!(choice.agent.version, "latest");
        assert_eq!(choice.model, "");
        assert_eq!(choice.count, 1);
    }

    /// Every `default-agents` shape `specs/Configuration.md` §Keys and
    /// `specs/TUI-PRD.md` §Configuration document deserializes, with `model`,
    /// `version` and `count` all optional.
    ///
    /// The flat shape — the one `specs/Configuration.md` says "is read as well"
    /// — was **not** read: there was no helper arm for it, so `{ software =
    /// "claude", model = "sonnet", count = 1 }` failed every arm. And the
    /// command-line spelling of `software` failed the nested shape too, because
    /// `AgentSoftwareBuild`'s derived `Deserialize` takes only the exact variant
    /// name.
    ///
    /// @tag ah-domain-types
    /// @tag unit
    #[test]
    fn every_documented_default_agents_shape_deserializes() {
        // `specs/TUI-PRD.md` §Configuration's own example.
        let flat: AgentChoice =
            serde_json::from_str(r#"{ "software": "claude", "model": "sonnet", "count": 1 }"#)
                .expect("the flat configuration shape");
        assert_eq!(flat.agent.software, AgentSoftware::Claude);
        assert_eq!(flat.agent.version, "latest");
        assert_eq!(flat.model, "sonnet");
        assert_eq!(flat.count, 1);

        // Flat, software only: `model` defaults, because `ah session new`
        // resolves only the software from this key.
        let bare: AgentChoice = serde_json::from_str(r#"{ "software": "claude-code" }"#)
            .expect("the flat shape with nothing but the software");
        assert_eq!(bare.agent.software, AgentSoftware::Claude);
        assert_eq!(bare.model, "");
        assert_eq!(bare.count, 1);

        // `specs/Configuration.md` §Keys' nested shape, in the command-line
        // spelling.
        let nested: AgentChoice = serde_json::from_str(
            r#"{ "agent": { "software": "claude", "version": "latest" }, "model": "sonnet" }"#,
        )
        .expect("the nested shape in the command-line spelling");
        assert_eq!(nested.agent.software, AgentSoftware::Claude);
        assert_eq!(nested.model, "sonnet");

        // Nested, software only.
        let nested_bare: AgentChoice =
            serde_json::from_str(r#"{ "agent": { "software": "claude" } }"#)
                .expect("the nested shape with nothing but the software");
        assert_eq!(nested_bare.agent.software, AgentSoftware::Claude);
        assert_eq!(nested_bare.agent.version, "latest");
        assert_eq!(nested_bare.model, "");

        // A flat entry naming no software at all is refused rather than read as
        // some agent: it is the one shape that cannot be completed.
        assert!(
            serde_json::from_str::<AgentChoice>(r#"{ "model": "sonnet" }"#).is_err(),
            "an entry naming no agent must not deserialize"
        );
        let error = serde_json::from_str::<AgentChoice>(r#"{ "software": "clade" }"#)
            .expect_err("an unknown spelling must not deserialize");
        assert!(
            error.to_string().contains("clade"),
            "the refusal must name the spelling it could not read: {error}"
        );
    }

    /// The **exact variant name wins** over the alias registry, which is what
    /// keeps `Cursor` and `AntiGravity` round-tripping.
    ///
    /// `AgentSoftware::Cursor` serializes as `"Cursor"`, whose *normalized*
    /// spelling the alias registry maps to `CursorCli` — a different agent —
    /// and `AntiGravity`/`Antigravity` collide the same way. A configuration
    /// reader that consulted the registry first would rewrite those two
    /// variants every time a document was read back.
    ///
    /// @tag ah-domain-types
    /// @tag unit
    #[test]
    fn the_exact_variant_name_wins_over_the_alias_registry() {
        // PREMISE: these two really are the collisions this ordering is for.
        // Without this, the assertions below pass under either ordering.
        assert_eq!(
            AgentSoftware::from_str_flexible("Cursor"),
            Some(AgentSoftware::CursorCli),
            "the premise failed: `Cursor` no longer collides in the registry"
        );
        assert_eq!(
            AgentSoftware::from_str_flexible("AntiGravity"),
            Some(AgentSoftware::Antigravity),
            "the premise failed: `AntiGravity` no longer collides in the registry"
        );

        assert_eq!(
            AgentSoftware::from_config_spelling("Cursor"),
            Some(AgentSoftware::Cursor)
        );
        assert_eq!(
            AgentSoftware::from_config_spelling("AntiGravity"),
            Some(AgentSoftware::AntiGravity)
        );
        // And the lowercase spellings still mean what the command line means.
        assert_eq!(
            AgentSoftware::from_config_spelling("cursor"),
            Some(AgentSoftware::CursorCli)
        );
        assert_eq!(
            AgentSoftware::from_config_spelling("antigravity"),
            Some(AgentSoftware::Antigravity)
        );

        // Every variant round-trips through its own serialized name, so no
        // agent can be renamed by being written to a file and read back.
        for software in AgentSoftware::all() {
            let serialized = serde_json::to_value(software).expect("serialize");
            let name = serialized.as_str().expect("a string");
            assert_eq!(
                AgentSoftware::from_config_spelling(name),
                Some(*software),
                "`{name}` did not read back as itself"
            );
        }
    }

    /// `AgentChoice`'s JSON Schema admits exactly the shapes its
    /// `Deserialize` admits, because it is **generated from the same
    /// definition**.
    ///
    /// The drift this replaces is the whole defect: the derived schema required
    /// `agent` and `model` and enumerated the PascalCase variant names, so
    /// `config_core` rejected every documented `default-agents` spelling and
    /// discarded the configuration file carrying it. Asserted structurally —
    /// against the helper's own schema — so the two cannot be changed apart.
    ///
    /// @tag ah-domain-types
    /// @tag unit
    #[test]
    fn the_schema_is_generated_from_the_deserializer() {
        let generator = &mut schemars::gen::SchemaGenerator::default();
        let from_choice = serde_json::to_value(<AgentChoice as schemars::JsonSchema>::json_schema(
            generator,
        ))
        .expect("schema to JSON");
        let from_helper = serde_json::to_value(
            <AgentChoiceHelper as schemars::JsonSchema>::json_schema(generator),
        )
        .expect("schema to JSON");
        assert_eq!(
            from_choice, from_helper,
            "AgentChoice's schema must be the deserializer's own, not a restatement"
        );

        // And the restatement that used to be there is really gone: the schema
        // must require neither `agent` nor `model`, and must not enumerate the
        // variant names.
        let rendered = from_choice.to_string();
        assert!(
            !rendered.contains("\"required\":[\"agent\",\"model\"]"),
            "the schema still requires the two keys the documented shapes omit: {rendered}"
        );
        assert!(
            !rendered.contains("\"CloudCopilot\""),
            "the schema still enumerates PascalCase variant names: {rendered}"
        );
    }

    #[test]
    fn deserialize_agent_choice_typescript_unknown_type_fails() {
        let json = r#"{ "type": "nonexistent-agent", "settings": { "model": "x" } }"#;
        let result: Result<AgentChoice, _> = serde_json::from_str(json);
        assert!(result.is_err());
    }

    #[test]
    fn serialize_agent_choice_uses_native_format() {
        let choice = AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Opencode,
                version: "latest".to_string(),
            },
            model: "sonnet".to_string(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        };

        let json = serde_json::to_value(&choice).unwrap();
        // Serialization should always use the native format
        assert!(json.get("agent").is_some());
        assert!(json.get("type").is_none());
        assert_eq!(json["model"], "sonnet");
    }

    #[test]
    // Pins the deprecated booleans' unchanged values (M2 P9b).
    #[allow(deprecated)]
    fn grok_agent_software_helpers() {
        let log_path = std::env::temp_dir().join(format!(
            "ah-domain-grok-supports-credentials-{}.log",
            std::process::id()
        ));
        std::fs::write(&log_path, "checking Grok AgentSoftware helpers\n")
            .expect("test log should be written");

        let grok = AgentSoftware::Grok;
        assert_eq!(grok.cli_arg(), "grok");
        assert_eq!(grok.display_name(), "Grok Build");
        assert_eq!(grok.acp_binary_name(), "grok");
        assert_eq!(grok.acp_args(), &["agent", "stdio"]);
        assert_eq!(grok.to_acp_command_string(), "grok agent stdio");
        assert_eq!(grok.proxy_agent_type(), "grok");
        assert!(grok.has_direct_launcher());
        assert!(grok.supports_acp());
        assert!(grok.supports_resume());
        assert!(grok.has_session_writer());
        assert_eq!(
            AgentSoftware::from_str_flexible("grok"),
            Some(AgentSoftware::Grok)
        );
        assert_eq!(
            AgentSoftware::from_str_flexible("grok-build"),
            Some(AgentSoftware::Grok)
        );
        assert!(AgentSoftware::all().contains(&AgentSoftware::Grok));
        assert!(AgentSoftware::acp_capable_variants().contains(&AgentSoftware::Grok));
    }

    /// Muse campaign M3: `AgentSoftware::Muse` answers every helper with the
    /// value specs/3rd-Party-Agents/Muse.md ("Catalog surfaces") gives for
    /// this stage. Exhaustive matches make a missing arm a compile error; this
    /// pins the values.
    #[test]
    // Pins the deprecated booleans' unchanged values (M2 P9b).
    #[allow(deprecated)]
    fn test_muse_agent_software_helpers() {
        let log_path = std::env::temp_dir().join(format!(
            "ah-domain-muse-agent-software-helpers-{}.log",
            std::process::id()
        ));
        std::fs::write(&log_path, "checking Muse AgentSoftware helpers\n")
            .expect("test log should be written");

        let muse = AgentSoftware::Muse;
        assert_eq!(muse.cli_arg(), "muse");
        assert_eq!(muse.to_string(), "muse");
        assert_eq!(muse.display_name(), "Muse Code");
        assert_eq!(muse.short_display_name(), "Muse Code");
        assert_eq!(muse.proxy_agent_type(), "muse");
        assert_eq!(muse.acp_binary_name(), "muse");
        assert!(muse.acp_args().is_empty());
        assert_eq!(muse.to_acp_command_string(), "muse");

        // No ACP endpoint; resume by session id; no session writer/watcher
        // or hooks yet (M5, M7); `ah muse` exists (M4); its Meta credentials
        // are stored and synced since SAC-M15.
        assert!(!muse.supports_acp());
        assert!(!AgentSoftware::acp_capable_variants().contains(&muse));
        assert!(muse.supports_resume());
        assert!(muse.has_direct_launcher());
        assert!(muse.supports_credentials());
        assert!(AgentSoftware::credential_capable_variants().contains(&muse));
        assert!(!muse.has_session_writer());
        assert!(!muse.has_session_watcher());
        assert!(!muse.has_snapshot_hooks());
        assert!(!muse.supports_sub_agents());
        assert!(!muse.supports_append_system_prompt());
        assert!(!muse.supports_replace_system_prompt());
        assert_eq!(
            muse.interrupted_subagent_resume_behavior(),
            InterruptedSubAgentResumeBehavior::NotApplicable
        );
        let credentials = muse.credential_switching_capability();
        assert_eq!(
            credentials.preferred_strategy,
            CredentialSwitchStrategy::FailClosed
        );
        assert_eq!(credentials.verified_version, "unclassified");
        // Muse's skill and MCP facets are the configuration facet's records
        // since SAC-M10 (`ah_agents` test `sac_m0_capability_facets_match_survey`).
        assert_eq!(muse.supports_plugins(), ExtensionPieceSupport::Unverified);
        let ProviderModel::HostedSubscription { hosts } = muse.provider_model() else {
            panic!("Muse ships its own hosted provider (Meta)");
        };
        assert!(hosts.iter().all(|h| h.scope == ProviderHostScope::HermeticTestOnly));
        assert!(hosts.iter().any(|h| h.host == "auth.meta.com" && h.forward_only));

        // Registry membership and every spelling.
        assert!(AgentSoftware::all().contains(&muse));
        for spelling in ["muse", "muse-code", "Muse_Code", "MuseCode", "MUSE"] {
            assert_eq!(
                AgentSoftware::from_str_flexible(spelling),
                Some(muse),
                "{spelling}"
            );
        }
        assert_eq!("muse-code".parse::<AgentSoftware>(), Ok(muse));
        assert_eq!(AgentSoftware::from_config_spelling("Muse"), Some(muse));
        assert_eq!(AgentSoftware::from_config_spelling("muse"), Some(muse));
        assert_eq!(AgentSoftware::from_str_flexible("musee"), None);
        #[cfg(feature = "clap")]
        {
            use clap::ValueEnum;
            assert_eq!(
                <AgentSoftware as ValueEnum>::from_str("muse", false),
                Ok(muse)
            );
            assert_eq!(
                <AgentSoftware as ValueEnum>::from_str("muse-code", false),
                Ok(muse)
            );
        }
    }

    /// ZCode campaign M5/M6: `AgentSoftware::Zcode` answers every helper with
    /// the value specs/3rd-Party-Agents/Zai-ZCode.md gives for this stage: no
    /// ACP, a direct launcher (`ah zcode`, M6), and no session pipeline, hooks
    /// or credential flow until their milestones (M8, M10, M18).
    #[test]
    // Pins the deprecated booleans' values too.
    #[allow(deprecated)]
    fn test_zcode_agent_software_helpers() {
        let log_path = std::env::temp_dir().join(format!(
            "ah-domain-zcode-agent-software-helpers-{}.log",
            std::process::id()
        ));
        std::fs::write(&log_path, "checking ZCode AgentSoftware helpers\n")
            .expect("test log should be written");

        let zcode = AgentSoftware::Zcode;
        assert_eq!(zcode.cli_arg(), "zcode");
        assert_eq!(zcode.to_string(), "zcode");
        assert_eq!(zcode.display_name(), "ZCode (Z.ai)");
        assert_eq!(zcode.short_display_name(), "ZCode (Z.ai)");
        assert_eq!(zcode.proxy_agent_type(), "zcode");
        assert_eq!(zcode.acp_binary_name(), "zcode");
        assert!(zcode.acp_args().is_empty());
        assert_eq!(zcode.to_acp_command_string(), "zcode");

        assert!(!zcode.supports_acp());
        assert!(!AgentSoftware::acp_capable_variants().contains(&zcode));
        assert!(zcode.has_direct_launcher());
        assert!(!zcode.supports_resume());
        assert!(!zcode.supports_credentials());
        assert!(!AgentSoftware::credential_capable_variants().contains(&zcode));
        assert!(!zcode.has_session_writer());
        assert!(!zcode.has_session_watcher());
        assert!(!zcode.has_snapshot_hooks());
        assert!(!zcode.supports_sub_agents());
        assert!(!zcode.supports_append_system_prompt());
        assert!(!zcode.supports_replace_system_prompt());
        assert!(!zcode.supports_tool_allow_list());
        assert_eq!(zcode.upstream_provider_id(), None);
        assert_eq!(
            zcode.interrupted_subagent_resume_behavior(),
            InterruptedSubAgentResumeBehavior::SynthesizeAbortedResult
        );
        let credentials = zcode.credential_switching_capability();
        assert_eq!(
            credentials.preferred_strategy,
            CredentialSwitchStrategy::FailClosed
        );
        assert_eq!(credentials.verified_version, "unclassified");
        // ZCode's skill and MCP facets: the configuration facet (SAC-M10).
        assert_eq!(zcode.supports_plugins(), ExtensionPieceSupport::Unverified);
        let ProviderModel::HostedSubscription { hosts } = zcode.provider_model() else {
            panic!("ZCode ships its own hosted provider (Z.ai)");
        };
        assert!(hosts.iter().all(|h| h.scope == ProviderHostScope::HermeticTestOnly));
        assert!(hosts.iter().any(|h| h.host == "chat.z.ai" && h.forward_only));

        // Registry membership and every spelling; `zai` and `glm` name the
        // provider, not this agent.
        assert!(AgentSoftware::all().contains(&zcode));
        for spelling in [
            "zcode",
            "z-code",
            "ZCode",
            "Z_Code",
            "zai-zcode",
            "ZaiZcode",
        ] {
            assert_eq!(
                AgentSoftware::from_str_flexible(spelling),
                Some(zcode),
                "{spelling}"
            );
        }
        for not_zcode in ["zai", "glm", "zcodee"] {
            assert_eq!(
                AgentSoftware::from_str_flexible(not_zcode),
                None,
                "{not_zcode}"
            );
        }
        assert_eq!("z-code".parse::<AgentSoftware>(), Ok(zcode));
        assert_eq!(AgentSoftware::from_config_spelling("Zcode"), Some(zcode));
        assert_eq!(AgentSoftware::from_config_spelling("zcode"), Some(zcode));
        #[cfg(feature = "clap")]
        {
            use clap::ValueEnum;
            for spelling in ["zcode", "z-code", "zai-zcode"] {
                assert_eq!(
                    <AgentSoftware as ValueEnum>::from_str(spelling, false),
                    Ok(zcode),
                    "{spelling}"
                );
            }
        }
    }

    /// MiniMax Code campaign M5/M6: `AgentSoftware::MinimaxCode` answers every
    /// helper with the value specs/3rd-Party-Agents/MiniMax-Code.md gives for
    /// this stage: ACP over `mcode acp`, the `ah minimax-code` direct launcher
    /// (M6), and no session pipeline, hooks or credential flow until their
    /// milestones (M8, M10, M18).
    #[test]
    // Pins the deprecated booleans' values too.
    #[allow(deprecated)]
    fn test_minimax_code_agent_software_helpers() {
        let log_path = std::env::temp_dir().join(format!(
            "ah-domain-minimax-code-agent-software-helpers-{}.log",
            std::process::id()
        ));
        std::fs::write(&log_path, "checking MiniMax Code AgentSoftware helpers\n")
            .expect("test log should be written");

        let mcode = AgentSoftware::MinimaxCode;
        assert_eq!(mcode.cli_arg(), "minimax-code");
        assert_eq!(mcode.to_string(), "minimax-code");
        assert_eq!(mcode.display_name(), "MiniMax Code");
        assert_eq!(mcode.short_display_name(), "MiniMax Code");
        assert_eq!(mcode.proxy_agent_type(), "minimax-code");
        assert_eq!(mcode.acp_binary_name(), "mcode");
        assert_eq!(mcode.acp_args(), &["acp"]);
        assert_eq!(mcode.to_acp_command_string(), "mcode acp");

        assert!(mcode.supports_acp());
        assert!(AgentSoftware::acp_capable_variants().contains(&mcode));
        assert!(mcode.has_direct_launcher());
        assert!(!mcode.supports_resume());
        assert!(!mcode.supports_credentials());
        assert!(!AgentSoftware::credential_capable_variants().contains(&mcode));
        assert!(!mcode.has_session_writer());
        assert!(!mcode.has_session_watcher());
        assert!(!mcode.has_snapshot_hooks());
        assert!(!mcode.supports_sub_agents());
        assert!(!mcode.supports_append_system_prompt());
        assert!(!mcode.supports_replace_system_prompt());
        assert!(!mcode.supports_tool_allow_list());
        assert_eq!(mcode.upstream_provider_id(), None);
        let credentials = mcode.credential_switching_capability();
        assert_eq!(
            credentials.preferred_strategy,
            CredentialSwitchStrategy::FailClosed
        );
        assert_eq!(credentials.verified_version, "unclassified");
        // MiniMax Code's MCP facet: the configuration facet (SAC-M10).
        let ProviderModel::HostedSubscription { hosts } = mcode.provider_model() else {
            panic!("MiniMax Code ships its own hosted provider (MiniMax)");
        };
        assert!(hosts.iter().all(|h| h.scope == ProviderHostScope::HermeticTestOnly));

        // Registry membership and every spelling; `minimax` names the
        // provider, not this agent.
        assert!(AgentSoftware::all().contains(&mcode));
        for spelling in [
            "minimax-code",
            "MiniMaxCode",
            "minimax_code",
            "mcode",
            "MCode",
        ] {
            assert_eq!(
                AgentSoftware::from_str_flexible(spelling),
                Some(mcode),
                "{spelling}"
            );
        }
        for not_mcode in ["minimax", "mmx", "minimax-cli"] {
            assert_eq!(
                AgentSoftware::from_str_flexible(not_mcode),
                None,
                "{not_mcode}"
            );
        }
        assert_eq!("mcode".parse::<AgentSoftware>(), Ok(mcode));
        assert_eq!(
            AgentSoftware::from_config_spelling("MinimaxCode"),
            Some(mcode)
        );
        #[cfg(feature = "clap")]
        {
            use clap::ValueEnum;
            for spelling in ["minimax-code", "mcode"] {
                assert_eq!(
                    <AgentSoftware as ValueEnum>::from_str(spelling, false),
                    Ok(mcode),
                    "{spelling}"
                );
            }
        }
    }

    #[test]
    fn test_grok_supports_credentials() {
        let log_path = std::env::temp_dir().join(format!(
            "ah-domain-grok-credential-capability-{}.log",
            std::process::id()
        ));
        std::fs::write(&log_path, "checking Grok credential capability\n")
            .expect("test log should be written");

        assert!(AgentSoftware::Grok.supports_credentials());
        assert!(AgentSoftware::credential_capable_variants().contains(&AgentSoftware::Grok));
    }

    #[test]
    fn roundtrip_agent_choice_native_format() {
        let original = AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Goose,
                version: "2.0".to_string(),
            },
            model: "gpt-5".to_string(),
            count: 3,
            settings: std::collections::HashMap::new(),
            display_name: Some("My Goose".to_string()),
            acp_stdio_launch_command: None,
            tier: None,
        };

        let json = serde_json::to_string(&original).unwrap();
        let deserialized: AgentChoice = serde_json::from_str(&json).unwrap();
        assert_eq!(original, deserialized);
    }
}
