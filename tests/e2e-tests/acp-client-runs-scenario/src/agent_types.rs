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
    /// Anthropic's Claude Code agent accessed via the claude-code-acp wrapper.
    /// Prefers Anthropic native API style.
    ClaudeCode,

    /// Goose agent with ACP support (from nix-ai-tools)
    ///
    /// Block's Goose agent with native ACP support via 'goose acp' subcommand.
    /// Prefers OpenAI-compatible API style.
    Goose,

    /// Mock agent for spec-compliant reference testing
    ///
    /// This is a hypothetical spec-compliant agent for testing the test infrastructure
    /// itself. It follows all ACP spec requirements exactly.
    MockAgent,
}

impl AgentType {
    /// Get the binary name for this agent type
    ///
    /// # Returns
    /// The name of the executable to spawn for this agent type
    pub fn binary_name(&self) -> &'static str {
        match self {
            AgentType::OpenCode => "opencode-local",
            AgentType::Codex => "codex-acp",
            AgentType::ClaudeCode => "claude-code-acp",
            AgentType::Goose => "goose",
            AgentType::MockAgent => "mock-agent",
        }
    }

    /// Get the ACP-specific command line arguments for this agent type
    ///
    /// # Returns
    /// Vector of arguments to pass when spawning the agent in ACP mode
    pub fn acp_args(&self) -> Vec<&'static str> {
        match self {
            AgentType::OpenCode => vec!["acp"],
            AgentType::Codex => vec![], // codex-acp binary launches directly in ACP mode
            AgentType::ClaudeCode => vec![], // claude-code-acp binary launches directly in ACP mode
            AgentType::Goose => vec!["acp"],
            AgentType::MockAgent => vec!["--mode", "acp"],
        }
    }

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
            AgentType::MockAgent => "mock-agent",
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
            AgentType::MockAgent => crate::config_gen::ApiStyle::OpenAi,
        }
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
/// Claude Code is accessed via the claude-code-acp wrapper from nix-ai-tools.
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

/// Behavior implementation for Goose agent
///
/// Goose is Block's agent with native ACP support via 'goose acp' subcommand.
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
        // No known quirks yet - will document as discovered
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
        AgentType::MockAgent => Box::new(MockAgentBehavior),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_agent_type_defaults() {
        let agent = AgentType::default();
        assert_eq!(agent, AgentType::OpenCode);
    }

    #[test]
    fn test_agent_type_binary_names() {
        assert_eq!(AgentType::OpenCode.binary_name(), "opencode-local");
        assert_eq!(AgentType::MockAgent.binary_name(), "mock-agent");
    }

    #[test]
    fn test_agent_type_acp_args() {
        assert_eq!(AgentType::OpenCode.acp_args(), vec!["acp"]);
        assert_eq!(AgentType::MockAgent.acp_args(), vec!["--mode", "acp"]);
    }

    #[test]
    fn test_agent_type_proxy_identifiers() {
        assert_eq!(AgentType::OpenCode.proxy_agent_type(), "opencode");
        assert_eq!(AgentType::MockAgent.proxy_agent_type(), "mock-agent");
    }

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

    #[test]
    fn test_opencode_quirks_documented() {
        let behavior = OpenCodeBehavior;
        let quirks = behavior.known_quirks();

        // Verify all major quirks are documented
        assert!(quirks.iter().any(|q| q.contains("EndTurn")));
        assert!(quirks.iter().any(|q| q.contains("CurrentModeUpdate")));
        assert!(quirks.iter().any(|q| q.contains("Permission")));
    }
}
