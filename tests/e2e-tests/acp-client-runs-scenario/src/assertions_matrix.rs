// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Behavior-aware assertion helpers for matrix testing.
//!
//! This module provides assertion functions that account for agent behavioral
//! differences when validating test results. This enables tests to be more
//! flexible and run across multiple agents with different quirks.
//!
//! # Agent Behaviors
//!
//! Different agents have different levels of ACP spec compliance. For example:
//! - OpenCode returns `StopReason::EndTurn` on cancellation (spec requires `Cancelled`)
//! - Some agents don't emit `CurrentModeUpdate` notifications
//! - Some agents only send permission requests for actual operations
//!
//! # Example
//!
//! ```no_run
//! use acp_client_runs_scenario::assertions_matrix::assert_stop_reason_for_agent;
//! use acp_client_runs_scenario::agent_types::AgentType;
//! use agent_client_protocol::StopReason;
//!
//! # fn example() -> anyhow::Result<()> {
//! let agent = AgentType::OpenCode;
//! let actual = StopReason::EndTurn;
//! let expected = StopReason::Cancelled;
//!
//! // This will pass for OpenCode (which has a known quirk)
//! // but would fail for spec-compliant agents
//! assert_stop_reason_for_agent(actual, expected, agent)?;
//! # Ok(())
//! # }
//! ```

use crate::agent_types::{AgentType, get_agent_behavior};
use agent_client_protocol::StopReason;
use ah_scenario_format::Scenario;
use anyhow::Result;
use tracing::{debug, warn};

/// Assert stop reason accounting for agent behavioral differences
///
/// This function compares actual and expected stop reasons, but allows for
/// known agent quirks. For example, OpenCode returns `EndTurn` instead of
/// `Cancelled` on session cancellation.
///
/// # Arguments
///
/// * `actual` - The stop reason actually received
/// * `expected` - The stop reason expected by the test
/// * `agent` - The agent type being tested
///
/// # Returns
///
/// `Ok(())` if the stop reason matches (accounting for quirks), `Err` otherwise
///
/// # Example
///
/// ```no_run
/// use acp_client_runs_scenario::assertions_matrix::assert_stop_reason_for_agent;
/// use acp_client_runs_scenario::agent_types::AgentType;
/// use agent_client_protocol::StopReason;
///
/// # fn example() -> anyhow::Result<()> {
/// // OpenCode returns EndTurn when spec requires Cancelled
/// assert_stop_reason_for_agent(
///     StopReason::EndTurn,
///     StopReason::Cancelled,
///     AgentType::OpenCode,
/// )?;
/// # Ok(())
/// # }
/// ```
pub fn assert_stop_reason_for_agent(
    actual: StopReason,
    expected: StopReason,
    agent: AgentType,
) -> Result<()> {
    // For cancellation, use agent-specific expected stop reason
    if expected == StopReason::Cancelled {
        let behavior = get_agent_behavior(agent);
        let agent_expected = behavior.expected_cancellation_stop_reason();

        if actual == agent_expected {
            debug!(
                "Stop reason matches agent behavior: {:?} for {:?}",
                actual, agent
            );
            Ok(())
        } else {
            anyhow::bail!(
                "Stop reason mismatch for {:?}: expected {:?} (agent-specific), got {:?}",
                agent,
                agent_expected,
                actual
            );
        }
    } else {
        // For non-cancellation stop reasons, expect exact match
        if actual == expected {
            Ok(())
        } else {
            anyhow::bail!(
                "Stop reason mismatch for {:?}: expected {:?}, got {:?}",
                agent,
                expected,
                actual
            );
        }
    }
}

/// Check if a scenario is compatible with an agent
///
/// This function examines the scenario to determine if it requires features
/// that the agent doesn't support. Scenarios that require unsupported features
/// should be skipped.
///
/// # Compatibility Checks
///
/// - **Thinking blocks**: Only Anthropic-based agents support thinking
/// - **Multimodal content**: Only some agents support images/audio
/// - **Authentication**: Some agents require explicit auth
///
/// # Arguments
///
/// * `scenario` - The scenario to check
/// * `agent` - The agent type to check compatibility with
///
/// # Returns
///
/// `true` if the scenario is compatible with the agent, `false` otherwise
///
/// # Example
///
/// ```no_run
/// use acp_client_runs_scenario::assertions_matrix::is_scenario_compatible;
/// use acp_client_runs_scenario::agent_types::AgentType;
/// use ah_scenario_format::Scenario;
///
/// # fn example(scenario: Scenario) -> bool {
/// let agent = AgentType::OpenCode;
///
/// if !is_scenario_compatible(&scenario, agent) {
///     println!("Skipping incompatible scenario for {:?}", agent);
///     return false;
/// }
/// # true
/// # }
/// ```
pub fn is_scenario_compatible(scenario: &Scenario, agent: AgentType) -> bool {
    let caps = agent.capabilities();

    // Check if scenario requires thinking blocks
    if scenario_requires_thinking(scenario) && !caps.supports_thinking {
        warn!(
            "Scenario '{}' requires thinking blocks but {:?} doesn't support them",
            scenario.name, agent
        );
        return false;
    }

    // Check if scenario requires multimodal support
    if scenario_requires_multimodal(scenario) && !caps.supports_multimodal {
        warn!(
            "Scenario '{}' requires multimodal support but {:?} doesn't support it",
            scenario.name, agent
        );
        return false;
    }

    // Scenario is compatible
    debug!(
        "Scenario '{}' is compatible with {:?}",
        scenario.name, agent
    );
    true
}

/// Check if a scenario requires thinking block support
///
/// This examines the scenario name, tags, and timeline events to determine
/// if thinking blocks are required.
///
/// # Heuristics
///
/// - Scenario name contains "thinking"
/// - Scenario has "thinking" tag
/// - Timeline events reference thinking blocks
///
/// # Arguments
///
/// * `scenario` - The scenario to check
///
/// # Returns
///
/// `true` if the scenario requires thinking blocks, `false` otherwise
fn scenario_requires_thinking(scenario: &Scenario) -> bool {
    // Check scenario name
    if scenario.name.to_lowercase().contains("thinking") {
        return true;
    }

    // Check tags
    if scenario.tags.iter().any(|tag| tag.to_lowercase().contains("thinking")) {
        return true;
    }

    // Check timeline events for thinking-related events
    // This is a simple heuristic - could be expanded based on actual
    // timeline event types in the scenario format
    for event in &scenario.timeline {
        let event_str = format!("{:?}", event).to_lowercase();
        if event_str.contains("thinking") || event_str.contains("thought") {
            return true;
        }
    }

    false
}

/// Check if a scenario requires multimodal support
///
/// This examines the scenario to determine if it requires image, audio,
/// or other multimodal content support.
///
/// # Heuristics
///
/// - Scenario name contains "multimodal", "image", "audio", etc.
/// - Scenario has relevant tags
/// - Timeline events reference multimodal content
///
/// # Arguments
///
/// * `scenario` - The scenario to check
///
/// # Returns
///
/// `true` if the scenario requires multimodal support, `false` otherwise
fn scenario_requires_multimodal(scenario: &Scenario) -> bool {
    // Keywords that indicate multimodal content
    let multimodal_keywords = ["multimodal", "image", "audio", "video", "screenshot"];

    // Check scenario name
    let name_lower = scenario.name.to_lowercase();
    if multimodal_keywords.iter().any(|kw| name_lower.contains(kw)) {
        return true;
    }

    // Check tags
    for tag in &scenario.tags {
        let tag_lower = tag.to_lowercase();
        if multimodal_keywords.iter().any(|kw| tag_lower.contains(kw)) {
            return true;
        }
    }

    // Check timeline events
    for event in &scenario.timeline {
        let event_str = format!("{:?}", event).to_lowercase();
        if multimodal_keywords.iter().any(|kw| event_str.contains(kw)) {
            return true;
        }
    }

    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies exact stop reason match passes for non-cancellation reasons.
    #[test]
    fn test_assert_stop_reason_exact_match() {
        // For non-cancellation, expect exact match
        assert!(
            assert_stop_reason_for_agent(
                StopReason::EndTurn,
                StopReason::EndTurn,
                AgentType::OpenCode
            )
            .is_ok()
        );

        assert!(
            assert_stop_reason_for_agent(
                StopReason::MaxTokens,
                StopReason::MaxTokens,
                AgentType::Codex
            )
            .is_ok()
        );
    }

    /// Tests OpenCode's quirk: EndTurn accepted when Cancelled expected.
    #[test]
    fn test_assert_stop_reason_cancellation_opencode() {
        // OpenCode returns EndTurn for cancellation (known quirk)
        assert!(
            assert_stop_reason_for_agent(
                StopReason::EndTurn,
                StopReason::Cancelled,
                AgentType::OpenCode
            )
            .is_ok()
        );
    }

    /// Tests spec-compliant agents return Cancelled for cancellation.
    #[test]
    fn test_assert_stop_reason_cancellation_spec_compliant() {
        // Spec-compliant agents should return Cancelled
        assert!(
            assert_stop_reason_for_agent(
                StopReason::Cancelled,
                StopReason::Cancelled,
                AgentType::MockAgent
            )
            .is_ok()
        );
    }

    /// Verifies mismatched stop reason fails assertion.
    #[test]
    fn test_assert_stop_reason_mismatch() {
        // Wrong stop reason should fail
        assert!(
            assert_stop_reason_for_agent(
                StopReason::MaxTokens,
                StopReason::EndTurn,
                AgentType::OpenCode
            )
            .is_err()
        );
    }

    /// Tests scenarios with "thinking" in name require thinking support.
    #[test]
    fn test_scenario_requires_thinking_by_name() {
        let scenario = Scenario {
            name: "thinking_simple".to_string(),
            tags: vec![],
            terminal_ref: None,
            initial_prompt: None,
            participants: vec![],
            repo: None,
            ah: None,
            server: None,
            acp: None,
            rules: None,
            timeline: vec![],
            expect: None,
            fleet: None,
        };

        assert!(scenario_requires_thinking(&scenario));
    }

    /// Tests scenarios tagged with "thinking" require thinking support.
    #[test]
    fn test_scenario_requires_thinking_by_tag() {
        let scenario = Scenario {
            name: "simple_test".to_string(),
            tags: vec!["thinking".to_string(), "basic".to_string()],
            terminal_ref: None,
            initial_prompt: None,
            participants: vec![],
            repo: None,
            ah: None,
            server: None,
            acp: None,
            rules: None,
            timeline: vec![],
            expect: None,
            fleet: None,
        };

        assert!(scenario_requires_thinking(&scenario));
    }

    /// Tests basic scenarios without thinking keywords return false.
    #[test]
    fn test_scenario_requires_thinking_none() {
        let scenario = Scenario {
            name: "simple_text".to_string(),
            tags: vec!["basic".to_string()],
            terminal_ref: None,
            initial_prompt: None,
            participants: vec![],
            repo: None,
            ah: None,
            server: None,
            acp: None,
            rules: None,
            timeline: vec![],
            expect: None,
            fleet: None,
        };

        assert!(!scenario_requires_thinking(&scenario));
    }

    /// Tests scenarios with "image" in name require multimodal support.
    #[test]
    fn test_scenario_requires_multimodal_by_name() {
        let scenario = Scenario {
            name: "rich_content_image".to_string(),
            tags: vec![],
            terminal_ref: None,
            initial_prompt: None,
            participants: vec![],
            repo: None,
            ah: None,
            server: None,
            acp: None,
            rules: None,
            timeline: vec![],
            expect: None,
            fleet: None,
        };

        assert!(scenario_requires_multimodal(&scenario));
    }

    /// Tests scenarios tagged with "multimodal" require multimodal support.
    #[test]
    fn test_scenario_requires_multimodal_by_tag() {
        let scenario = Scenario {
            name: "test_scenario".to_string(),
            tags: vec!["multimodal".to_string()],
            terminal_ref: None,
            initial_prompt: None,
            participants: vec![],
            repo: None,
            ah: None,
            server: None,
            acp: None,
            rules: None,
            timeline: vec![],
            expect: None,
            fleet: None,
        };

        assert!(scenario_requires_multimodal(&scenario));
    }

    /// Verifies thinking scenarios compatible with ClaudeCode, not OpenCode.
    #[test]
    fn test_scenario_compatibility_thinking() {
        let thinking_scenario = Scenario {
            name: "thinking_simple".to_string(),
            tags: vec![],
            terminal_ref: None,
            initial_prompt: None,
            participants: vec![],
            repo: None,
            ah: None,
            server: None,
            acp: None,
            rules: None,
            timeline: vec![],
            expect: None,
            fleet: None,
        };

        // ClaudeCode supports thinking
        assert!(is_scenario_compatible(
            &thinking_scenario,
            AgentType::ClaudeCode
        ));

        // OpenCode doesn't support thinking
        assert!(!is_scenario_compatible(
            &thinking_scenario,
            AgentType::OpenCode
        ));
    }

    /// Verifies multimodal scenarios compatible with ClaudeCode, not OpenCode.
    #[test]
    fn test_scenario_compatibility_multimodal() {
        let multimodal_scenario = Scenario {
            name: "test_with_image".to_string(),
            tags: vec![],
            terminal_ref: None,
            initial_prompt: None,
            participants: vec![],
            repo: None,
            ah: None,
            server: None,
            acp: None,
            rules: None,
            timeline: vec![],
            expect: None,
            fleet: None,
        };

        // ClaudeCode supports multimodal
        assert!(is_scenario_compatible(
            &multimodal_scenario,
            AgentType::ClaudeCode
        ));

        // OpenCode doesn't support multimodal
        assert!(!is_scenario_compatible(
            &multimodal_scenario,
            AgentType::OpenCode
        ));
    }

    /// Tests basic scenarios are compatible with all agent types.
    #[test]
    fn test_scenario_compatibility_basic() {
        let basic_scenario = Scenario {
            name: "simple_text".to_string(),
            tags: vec!["basic".to_string()],
            terminal_ref: None,
            initial_prompt: None,
            participants: vec![],
            repo: None,
            ah: None,
            server: None,
            acp: None,
            rules: None,
            timeline: vec![],
            expect: None,
            fleet: None,
        };

        // Basic scenarios should work with all agents
        assert!(is_scenario_compatible(&basic_scenario, AgentType::OpenCode));
        assert!(is_scenario_compatible(&basic_scenario, AgentType::Codex));
        assert!(is_scenario_compatible(
            &basic_scenario,
            AgentType::ClaudeCode
        ));
        assert!(is_scenario_compatible(&basic_scenario, AgentType::Goose));
        assert!(is_scenario_compatible(&basic_scenario, AgentType::Grok));
        assert!(is_scenario_compatible(
            &basic_scenario,
            AgentType::AntiGravity
        ));
    }
}
