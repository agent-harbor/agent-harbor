// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! ACP Agent Type definitions for the Loop Driver.
//!
//! This module defines the supported ACP agent types and provides utilities
//! for converting between agent types and their launch commands.
//!
//! # Supported Agents
//!
//! | Type        | Binary           | ACP Args | Description                           |
//! |-------------|------------------|----------|---------------------------------------|
//! | opencode    | opencode-local   | acp      | OpenCode agent (default)              |
//! | codex       | codex-acp        | (none)   | OpenAI Codex via nix-ai-tools wrapper |
//! | claude      | claude-code-acp  | (none)   | Claude Code via nix-ai-tools wrapper  |
//! | goose       | goose            | acp      | Block's Goose agent                   |
//! | mock-agent  | mock-agent       | --mode acp | Test agent for development          |
//!
//! # Usage
//!
//! ```ignore
//! use loop_driver_poc::agent_type::AcpAgentType;
//!
//! // From CLI argument
//! let agent_type = AcpAgentType::from_str("claude").unwrap();
//!
//! // Get the command string
//! let cmd = agent_type.to_command_string();
//! assert_eq!(cmd, "claude-code-acp");
//! ```

use ah_domain_types::AgentSoftware;
use clap::ValueEnum;
use std::fmt;
use std::str::FromStr;

/// Supported ACP agent types for the Loop Driver.
///
/// Each agent type maps to a specific binary and set of arguments
/// required to launch the agent in ACP mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, ValueEnum)]
pub enum AcpAgentType {
    /// OpenCode agent with native ACP support.
    ///
    /// Launches as: `opencode-local acp`
    /// This is the default agent for the loop driver.
    #[default]
    #[value(name = "opencode")]
    OpenCode,

    /// OpenAI Codex CLI agent via the codex-acp wrapper.
    ///
    /// Launches as: `codex-acp`
    /// Requires codex-acp from nix-ai-tools to be installed.
    #[value(name = "codex")]
    Codex,

    /// Anthropic Claude Code agent via the claude-code-acp wrapper.
    ///
    /// Launches as: `claude-code-acp`
    /// Requires claude-code-acp from nix-ai-tools to be installed.
    #[value(name = "claude")]
    ClaudeCode,

    /// Block's Goose agent with native ACP support.
    ///
    /// Launches as: `goose acp`
    #[value(name = "goose")]
    Goose,

    /// Mock agent for testing and development.
    ///
    /// Launches as: `mock-agent --mode acp`
    /// Useful for testing loop driver behavior without real LLM calls.
    #[value(name = "mock-agent")]
    MockAgent,
}

impl From<AgentSoftware> for AcpAgentType {
    /// Convert from the canonical AgentSoftware type to AcpAgentType.
    ///
    /// Note: AgentSoftware variants that don't have ACP support (like Copilot,
    /// Gemini, Qwen, CursorCli, Acp) will map to OpenCode as a fallback.
    /// Cloud agents (CloudCodex, CloudCopilot, CloudCursor, CloudJules) have their
    /// own ACP implementations via TypeScript adapters.
    fn from(software: AgentSoftware) -> Self {
        match software {
            AgentSoftware::Opencode => AcpAgentType::OpenCode,
            AgentSoftware::Codex => AcpAgentType::Codex,
            AgentSoftware::Claude => AcpAgentType::ClaudeCode,
            AgentSoftware::Goose => AcpAgentType::Goose,
            // Cloud agents use their own types
            // TODO: These should probably have dedicated AcpAgentType variants
            AgentSoftware::CloudCodex => AcpAgentType::Codex,
            AgentSoftware::CloudCopilot => AcpAgentType::OpenCode,
            AgentSoftware::CloudCursor => AcpAgentType::OpenCode,
            AgentSoftware::CloudJules => AcpAgentType::OpenCode,
            // Agents without ACP support fallback to OpenCode
            AgentSoftware::Copilot
            | AgentSoftware::Gemini
            | AgentSoftware::Qwen
            | AgentSoftware::CursorCli
            | AgentSoftware::Acp
            | AgentSoftware::Amp
            | AgentSoftware::Grok
            | AgentSoftware::Muse
            | AgentSoftware::Zcode
            | AgentSoftware::MinimaxCode
            | AgentSoftware::AntiGravity
            | AgentSoftware::Cursor
            | AgentSoftware::Antigravity => AcpAgentType::OpenCode,
        }
    }
}

impl TryFrom<AcpAgentType> for AgentSoftware {
    type Error = &'static str;

    /// Try to convert from AcpAgentType to the canonical AgentSoftware.
    ///
    /// Note: MockAgent doesn't have a corresponding AgentSoftware variant since it's
    /// a test-only implementation.
    fn try_from(agent: AcpAgentType) -> Result<Self, Self::Error> {
        match agent {
            AcpAgentType::OpenCode => Ok(AgentSoftware::Opencode),
            AcpAgentType::Codex => Ok(AgentSoftware::Codex),
            AcpAgentType::ClaudeCode => Ok(AgentSoftware::Claude),
            AcpAgentType::Goose => Ok(AgentSoftware::Goose),
            AcpAgentType::MockAgent => {
                Err("MockAgent is test-only and has no AgentSoftware equivalent")
            }
        }
    }
}

impl AcpAgentType {
    /// Get the binary name for this agent type.
    ///
    /// # Returns
    /// The name of the executable to spawn for this agent type.
    pub fn binary_name(&self) -> &'static str {
        match self {
            AcpAgentType::OpenCode => "opencode-local",
            AcpAgentType::Codex => "codex-acp",
            AcpAgentType::ClaudeCode => "claude-code-acp",
            AcpAgentType::Goose => "goose",
            AcpAgentType::MockAgent => "mock-agent",
        }
    }

    /// Get the ACP-specific command line arguments for this agent type.
    ///
    /// # Returns
    /// Vector of arguments to pass when spawning the agent in ACP mode.
    pub fn acp_args(&self) -> Vec<&'static str> {
        match self {
            AcpAgentType::OpenCode => vec!["acp"],
            AcpAgentType::Codex => vec![], // codex-acp launches directly in ACP mode
            AcpAgentType::ClaudeCode => vec![], // claude-code-acp launches directly in ACP mode
            AcpAgentType::Goose => vec!["acp"],
            AcpAgentType::MockAgent => vec!["--mode", "acp"],
        }
    }

    /// Convert this agent type to a command string suitable for AcpLaunchCommand.
    ///
    /// # Returns
    /// A shell-style command string (e.g., "opencode-local acp", "claude-code-acp").
    pub fn to_command_string(&self) -> String {
        let args = self.acp_args();
        if args.is_empty() {
            self.binary_name().to_string()
        } else {
            format!("{} {}", self.binary_name(), args.join(" "))
        }
    }

    /// Get a human-readable display name for this agent type.
    pub fn display_name(&self) -> &'static str {
        match self {
            AcpAgentType::OpenCode => "OpenCode",
            AcpAgentType::Codex => "Codex",
            AcpAgentType::ClaudeCode => "Claude Code",
            AcpAgentType::Goose => "Goose",
            AcpAgentType::MockAgent => "Mock Agent",
        }
    }

    /// Get a description of this agent type.
    pub fn description(&self) -> &'static str {
        match self {
            AcpAgentType::OpenCode => "OpenCode agent with native ACP support (default)",
            AcpAgentType::Codex => "OpenAI Codex CLI via codex-acp wrapper",
            AcpAgentType::ClaudeCode => "Anthropic Claude Code via claude-code-acp wrapper",
            AcpAgentType::Goose => "Block's Goose agent with native ACP support",
            AcpAgentType::MockAgent => "Mock agent for testing (no real LLM calls)",
        }
    }

    /// Check if this agent type requires a wrapper binary from nix-ai-tools.
    pub fn requires_wrapper(&self) -> bool {
        matches!(self, AcpAgentType::Codex | AcpAgentType::ClaudeCode)
    }

    /// Get all available agent types.
    pub fn all() -> &'static [AcpAgentType] {
        &[
            AcpAgentType::OpenCode,
            AcpAgentType::Codex,
            AcpAgentType::ClaudeCode,
            AcpAgentType::Goose,
            AcpAgentType::MockAgent,
        ]
    }
}

impl fmt::Display for AcpAgentType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.display_name())
    }
}

impl FromStr for AcpAgentType {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "opencode" | "opencode-local" => Ok(AcpAgentType::OpenCode),
            "codex" | "codex-acp" => Ok(AcpAgentType::Codex),
            "claude" | "claude-code" | "claude-code-acp" => Ok(AcpAgentType::ClaudeCode),
            "goose" => Ok(AcpAgentType::Goose),
            "mock" | "mock-agent" => Ok(AcpAgentType::MockAgent),
            _ => Err(format!(
                "Unknown agent type '{}'. Valid types: opencode, codex, claude, goose, mock-agent",
                s
            )),
        }
    }
}

/// Configuration for agent selection in the loop driver.
///
/// This struct holds the resolved agent command string, handling both
/// predefined agent types and custom command strings.
#[derive(Debug, Clone)]
pub struct AgentConfig {
    /// The command string to launch the agent (e.g., "opencode-local acp").
    pub command: String,

    /// The agent type if using a predefined type, None for custom commands.
    pub agent_type: Option<AcpAgentType>,
}

impl AgentConfig {
    /// Create an AgentConfig from a predefined agent type.
    pub fn from_type(agent_type: AcpAgentType) -> Self {
        Self {
            command: agent_type.to_command_string(),
            agent_type: Some(agent_type),
        }
    }

    /// Create an AgentConfig from a custom command string.
    pub fn from_command(command: String) -> Self {
        Self {
            command,
            agent_type: None,
        }
    }

    /// Resolve agent configuration from CLI arguments.
    ///
    /// # Arguments
    /// * `agent_type` - Optional predefined agent type
    /// * `agent_cmd` - Optional custom command string
    ///
    /// # Returns
    /// An AgentConfig, preferring custom command if both are provided.
    pub fn resolve(agent_type: Option<AcpAgentType>, agent_cmd: Option<String>) -> Self {
        // Custom command takes precedence
        if let Some(cmd) = agent_cmd {
            return Self::from_command(cmd);
        }

        // Use agent type or default to OpenCode
        Self::from_type(agent_type.unwrap_or_default())
    }

    /// Get a display name for this agent configuration.
    pub fn display_name(&self) -> String {
        if let Some(agent_type) = &self.agent_type {
            agent_type.display_name().to_string()
        } else {
            format!("Custom ({})", self.command)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr as StdFromStr;

    /// Verifies each AcpAgentType produces the correct command string.
    #[test]
    fn test_agent_type_to_command_string() {
        assert_eq!(
            AcpAgentType::OpenCode.to_command_string(),
            "opencode-local acp"
        );
        assert_eq!(AcpAgentType::Codex.to_command_string(), "codex-acp");
        assert_eq!(
            AcpAgentType::ClaudeCode.to_command_string(),
            "claude-code-acp"
        );
        assert_eq!(AcpAgentType::Goose.to_command_string(), "goose acp");
        assert_eq!(
            AcpAgentType::MockAgent.to_command_string(),
            "mock-agent --mode acp"
        );
    }

    /// Tests parsing agent types from various string aliases.
    #[test]
    fn test_agent_type_from_str() {
        // Use explicit FromStr trait to avoid conflict with clap::ValueEnum::from_str
        assert_eq!(
            <AcpAgentType as StdFromStr>::from_str("opencode").unwrap(),
            AcpAgentType::OpenCode
        );
        assert_eq!(
            <AcpAgentType as StdFromStr>::from_str("codex").unwrap(),
            AcpAgentType::Codex
        );
        assert_eq!(
            <AcpAgentType as StdFromStr>::from_str("claude").unwrap(),
            AcpAgentType::ClaudeCode
        );
        assert_eq!(
            <AcpAgentType as StdFromStr>::from_str("claude-code").unwrap(),
            AcpAgentType::ClaudeCode
        );
        assert_eq!(
            <AcpAgentType as StdFromStr>::from_str("goose").unwrap(),
            AcpAgentType::Goose
        );
        assert_eq!(
            <AcpAgentType as StdFromStr>::from_str("mock-agent").unwrap(),
            AcpAgentType::MockAgent
        );
    }

    /// Ensures agent type parsing is case-insensitive.
    #[test]
    fn test_agent_type_from_str_case_insensitive() {
        assert_eq!(
            <AcpAgentType as StdFromStr>::from_str("OpenCode").unwrap(),
            AcpAgentType::OpenCode
        );
        assert_eq!(
            <AcpAgentType as StdFromStr>::from_str("CLAUDE").unwrap(),
            AcpAgentType::ClaudeCode
        );
    }

    /// Verifies unknown agent type strings return an error.
    #[test]
    fn test_agent_type_from_str_error() {
        assert!(<AcpAgentType as StdFromStr>::from_str("unknown").is_err());
    }

    /// Tests AgentConfig resolution with defaults, explicit types, and custom commands.
    #[test]
    fn test_agent_config_resolve() {
        // Default to OpenCode
        let config = AgentConfig::resolve(None, None);
        assert_eq!(config.command, "opencode-local acp");
        assert_eq!(config.agent_type, Some(AcpAgentType::OpenCode));

        // Use specified type
        let config = AgentConfig::resolve(Some(AcpAgentType::ClaudeCode), None);
        assert_eq!(config.command, "claude-code-acp");
        assert_eq!(config.agent_type, Some(AcpAgentType::ClaudeCode));

        // Custom command takes precedence
        let config = AgentConfig::resolve(
            Some(AcpAgentType::OpenCode),
            Some("my-custom-agent --acp".to_string()),
        );
        assert_eq!(config.command, "my-custom-agent --acp");
        assert_eq!(config.agent_type, None);
    }

    /// Verifies each agent type returns the correct binary name.
    #[test]
    fn test_binary_names() {
        assert_eq!(AcpAgentType::OpenCode.binary_name(), "opencode-local");
        assert_eq!(AcpAgentType::Codex.binary_name(), "codex-acp");
        assert_eq!(AcpAgentType::ClaudeCode.binary_name(), "claude-code-acp");
        assert_eq!(AcpAgentType::Goose.binary_name(), "goose");
        assert_eq!(AcpAgentType::MockAgent.binary_name(), "mock-agent");
    }

    /// Verifies which agent types require a wrapper process.
    #[test]
    fn test_requires_wrapper() {
        assert!(!AcpAgentType::OpenCode.requires_wrapper());
        assert!(AcpAgentType::Codex.requires_wrapper());
        assert!(AcpAgentType::ClaudeCode.requires_wrapper());
        assert!(!AcpAgentType::Goose.requires_wrapper());
        assert!(!AcpAgentType::MockAgent.requires_wrapper());
    }
}
