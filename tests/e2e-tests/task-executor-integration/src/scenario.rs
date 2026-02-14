// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Coordinated scenario file parsing for multi-role long-horizon testing.
//!
//! Unlike single-agent scenarios, long-horizon testing requires coordinated scenarios
//! where multiple agent roles participate in a scripted interaction. This module
//! provides the data structures and parsing logic for these multi-role scenarios.
//!
//! # Scenario Format
//!
//! Coordinated scenarios use a YAML format that defines:
//! - Metadata about the test (name, description, expected outcomes)
//! - Role-specific scenario definitions for each agent role
//! - Expected events for verification
//!
//! ```yaml
//! meta:
//!   name: full-loop-implementation-review-supervisor
//!   description: Tests ONE-OFF strategy flow
//!   expected_iterations: 1
//!   expected_outcome: development_complete
//!
//! roles:
//!   startup_agent:
//!     api_style: anthropic
//!     turns:
//!       - prompt_contains: "Analyze this task"
//!         response:
//!           content: "I recommend the ONE-OFF strategy."
//!           tool_calls: []
//!           stop_reason: end_turn
//!         structured_output:
//!           strategy: ONE_OFF
//!           reasoning: "Simple task"
//!
//!   implementation:
//!     api_style: anthropic
//!     turns:
//!       - prompt_contains: "Implement"
//!         response:
//!           content: "I'll create the file."
//!           tool_calls:
//!             - name: write_file
//!               arguments:
//!                 path: "src/hello.py"
//!                 content: "def greet(): ..."
//!           stop_reason: tool_use
//!
//! expected_events:
//!   - type: session_started
//!     role: startup_agent
//!   - type: strategy_selected
//!     strategy: ONE_OFF
//! ```

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

use crate::{Result, TestError};

/// Top-level structure for a coordinated multi-role scenario.
///
/// A coordinated scenario contains metadata, role-specific scenarios, and
/// expected events for verification after test execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoordinatedScenario {
    /// Scenario metadata (name, description, expected outcomes).
    pub meta: ScenarioMeta,

    /// Role-specific scenarios keyed by role identifier.
    /// Common roles: startup_agent, implementation, coordinator, reviewer_*, supervisor
    pub roles: HashMap<String, RoleScenario>,

    /// Expected events to verify after test execution.
    #[serde(default)]
    pub expected_events: Vec<ExpectedEvent>,
}

impl CoordinatedScenario {
    /// Load a coordinated scenario from a YAML file.
    pub fn load(path: &Path) -> Result<Self> {
        let content = std::fs::read_to_string(path).map_err(|e| {
            TestError::ScenarioLoad(format!(
                "Failed to read scenario file {}: {}",
                path.display(),
                e
            ))
        })?;

        Self::from_yaml(&content).map_err(|e| {
            TestError::ScenarioLoad(format!(
                "Failed to parse scenario file {}: {}",
                path.display(),
                e
            ))
        })
    }

    /// Parse a coordinated scenario from YAML content.
    pub fn from_yaml(content: &str) -> std::result::Result<Self, serde_yaml::Error> {
        serde_yaml::from_str(content)
    }

    /// Get the scenario for a specific role.
    pub fn get_role(&self, role: &str) -> Option<&RoleScenario> {
        self.roles.get(role)
    }

    /// Get all role identifiers in this scenario.
    pub fn role_names(&self) -> Vec<&str> {
        self.roles.keys().map(|s| s.as_str()).collect()
    }

    /// Validate the scenario structure.
    ///
    /// Checks that:
    /// - At least one role is defined
    /// - Each role has at least one turn
    /// - Turn responses have valid structure
    pub fn validate(&self) -> Result<()> {
        if self.roles.is_empty() {
            return Err(TestError::ScenarioLoad(
                "Scenario must define at least one role".to_string(),
            ));
        }

        for (role_name, role_scenario) in &self.roles {
            if role_scenario.turns.is_empty() {
                return Err(TestError::ScenarioLoad(format!(
                    "Role '{}' must have at least one turn",
                    role_name
                )));
            }

            for (idx, turn) in role_scenario.turns.iter().enumerate() {
                // Validate that turns have a way to match incoming prompts
                if turn.prompt_contains.is_none() && turn.prompt_matches.is_none() {
                    return Err(TestError::ScenarioLoad(format!(
                        "Turn {} in role '{}' must have either prompt_contains or prompt_matches",
                        idx, role_name
                    )));
                }
            }
        }

        Ok(())
    }
}

/// Metadata about the coordinated scenario.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScenarioMeta {
    /// Human-readable name for the scenario.
    pub name: String,

    /// Description of what the scenario tests.
    pub description: String,

    /// Expected number of loop iterations (for loop tests).
    #[serde(default)]
    pub expected_iterations: Option<u32>,

    /// Expected final outcome (e.g., "development_complete", "max_iterations_exceeded").
    #[serde(default)]
    pub expected_outcome: Option<String>,

    /// Tags for filtering and categorization.
    #[serde(default)]
    pub tags: Vec<String>,
}

/// Scenario definition for a specific agent role.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoleScenario {
    /// API style this role uses (e.g., "anthropic", "openai").
    pub api_style: String,

    /// Sequence of turns (prompt/response pairs) for this role.
    pub turns: Vec<ScenarioTurn>,
}

/// A single turn in a role's scenario (prompt matcher + response).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScenarioTurn {
    /// Simple substring match for incoming prompt.
    #[serde(default)]
    pub prompt_contains: Option<String>,

    /// Regex pattern for incoming prompt matching.
    #[serde(default)]
    pub prompt_matches: Option<String>,

    /// The response to return when the prompt matches.
    pub response: TurnResponse,

    /// Optional structured output for the response (e.g., strategy selection).
    #[serde(default)]
    pub structured_output: Option<serde_json::Value>,
}

impl ScenarioTurn {
    /// Check if this turn matches the given prompt.
    pub fn matches_prompt(&self, prompt: &str) -> bool {
        if let Some(contains) = &self.prompt_contains {
            if prompt.contains(contains) {
                return true;
            }
        }

        if let Some(pattern) = &self.prompt_matches {
            // Simple regex matching - in production would use regex crate
            if prompt.contains(pattern) {
                return true;
            }
        }

        false
    }
}

/// Response definition for a scenario turn.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnResponse {
    /// Text content of the response.
    pub content: String,

    /// Tool calls to include in the response.
    #[serde(default)]
    pub tool_calls: Vec<ToolCall>,

    /// Stop reason for the response.
    #[serde(default = "default_stop_reason")]
    pub stop_reason: String,
}

fn default_stop_reason() -> String {
    "end_turn".to_string()
}

/// A tool call definition in a scenario response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    /// Name of the tool being called.
    pub name: String,

    /// Arguments to pass to the tool.
    #[serde(default)]
    pub arguments: serde_json::Value,
}

/// An expected event for verification after test execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ExpectedEvent {
    /// A session was started for a role.
    #[serde(rename = "session_started")]
    SessionStarted {
        /// The role that started a session.
        role: String,
    },

    /// A session completed for a role.
    #[serde(rename = "session_completed")]
    SessionCompleted {
        /// The role that completed a session.
        role: String,
    },

    /// A strategy was selected by the startup agent.
    #[serde(rename = "strategy_selected")]
    StrategySelected {
        /// The strategy that was selected.
        strategy: String,
    },

    /// A tool was used by an agent.
    #[serde(rename = "tool_use")]
    ToolUse {
        /// Name of the tool that was called.
        name: String,
    },

    /// Reviewers were selected by the coordinator.
    #[serde(rename = "reviewers_selected")]
    ReviewersSelected {
        /// Number of reviewers selected.
        count: u32,
    },

    /// A decision was made by the supervisor.
    #[serde(rename = "decision")]
    Decision {
        /// The decision value (e.g., "DEVELOPMENT_COMPLETE", "CONTINUE").
        value: String,
    },

    /// A generic event with custom type and properties.
    #[serde(rename = "custom")]
    Custom {
        /// Custom event type identifier.
        event_type: String,
        /// Custom properties for matching.
        #[serde(default)]
        properties: HashMap<String, serde_json::Value>,
    },
}

impl ExpectedEvent {
    /// Get a human-readable description of this expected event.
    pub fn description(&self) -> String {
        match self {
            ExpectedEvent::SessionStarted { role } => format!("session_started(role={})", role),
            ExpectedEvent::SessionCompleted { role } => format!("session_completed(role={})", role),
            ExpectedEvent::StrategySelected { strategy } => {
                format!("strategy_selected(strategy={})", strategy)
            }
            ExpectedEvent::ToolUse { name } => format!("tool_use(name={})", name),
            ExpectedEvent::ReviewersSelected { count } => {
                format!("reviewers_selected(count={})", count)
            }
            ExpectedEvent::Decision { value } => format!("decision(value={})", value),
            ExpectedEvent::Custom {
                event_type,
                properties,
            } => format!("custom(type={}, props={:?})", event_type, properties),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_SCENARIO: &str = r#"
meta:
  name: simple-one-off-test
  description: Tests ONE-OFF strategy selection
  expected_iterations: 1
  expected_outcome: development_complete
  tags:
    - e2e
    - one-off

roles:
  startup_agent:
    api_style: anthropic
    turns:
      - prompt_contains: "Analyze"
        response:
          content: "I recommend ONE-OFF strategy."
          tool_calls: []
          stop_reason: end_turn
        structured_output:
          strategy: "ONE_OFF"
          reasoning: "Simple task"

  implementation:
    api_style: anthropic
    turns:
      - prompt_contains: "Implement"
        response:
          content: "Creating the file."
          tool_calls:
            - name: write_file
              arguments:
                path: "hello.py"
                content: "print('hello')"
          stop_reason: tool_use

expected_events:
  - type: session_started
    role: startup_agent
  - type: strategy_selected
    strategy: ONE_OFF
  - type: session_started
    role: implementation
  - type: tool_use
    name: write_file
"#;

    /// Verifies coordinated scenario YAML parsing.
    #[test]
    fn test_scenario_parsing() {
        let scenario =
            CoordinatedScenario::from_yaml(SAMPLE_SCENARIO).expect("Should parse scenario");

        assert_eq!(scenario.meta.name, "simple-one-off-test");
        assert_eq!(scenario.meta.expected_iterations, Some(1));
        assert_eq!(
            scenario.meta.expected_outcome,
            Some("development_complete".to_string())
        );
        assert!(scenario.meta.tags.contains(&"e2e".to_string()));
    }

    /// Verifies role scenarios are correctly parsed.
    #[test]
    fn test_role_parsing() {
        let scenario =
            CoordinatedScenario::from_yaml(SAMPLE_SCENARIO).expect("Should parse scenario");

        assert_eq!(scenario.roles.len(), 2);

        let startup = scenario.get_role("startup_agent").expect("Should have startup_agent");
        assert_eq!(startup.api_style, "anthropic");
        assert_eq!(startup.turns.len(), 1);

        let impl_role = scenario.get_role("implementation").expect("Should have implementation");
        assert_eq!(impl_role.turns.len(), 1);
        assert_eq!(impl_role.turns[0].response.tool_calls.len(), 1);
        assert_eq!(impl_role.turns[0].response.tool_calls[0].name, "write_file");
    }

    /// Verifies expected events are correctly parsed.
    #[test]
    fn test_expected_events_parsing() {
        let scenario =
            CoordinatedScenario::from_yaml(SAMPLE_SCENARIO).expect("Should parse scenario");

        assert_eq!(scenario.expected_events.len(), 4);

        match &scenario.expected_events[0] {
            ExpectedEvent::SessionStarted { role } => {
                assert_eq!(role, "startup_agent");
            }
            _ => panic!("Expected SessionStarted event"),
        }

        match &scenario.expected_events[1] {
            ExpectedEvent::StrategySelected { strategy } => {
                assert_eq!(strategy, "ONE_OFF");
            }
            _ => panic!("Expected StrategySelected event"),
        }
    }

    /// Verifies turn prompt matching logic.
    #[test]
    fn test_turn_prompt_matching() {
        let turn = ScenarioTurn {
            prompt_contains: Some("Analyze".to_string()),
            prompt_matches: None,
            response: TurnResponse {
                content: "Test".to_string(),
                tool_calls: vec![],
                stop_reason: "end_turn".to_string(),
            },
            structured_output: None,
        };

        assert!(turn.matches_prompt("Please Analyze this task"));
        assert!(turn.matches_prompt("Analyze"));
        assert!(!turn.matches_prompt("Please review this"));
    }

    /// Verifies scenario validation catches missing roles.
    #[test]
    fn test_scenario_validation_empty_roles() {
        let scenario = CoordinatedScenario {
            meta: ScenarioMeta {
                name: "test".to_string(),
                description: "test".to_string(),
                expected_iterations: None,
                expected_outcome: None,
                tags: vec![],
            },
            roles: HashMap::new(),
            expected_events: vec![],
        };

        assert!(scenario.validate().is_err());
    }

    /// Verifies scenario validation catches missing turns.
    #[test]
    fn test_scenario_validation_empty_turns() {
        let mut roles = HashMap::new();
        roles.insert(
            "test_role".to_string(),
            RoleScenario {
                api_style: "anthropic".to_string(),
                turns: vec![],
            },
        );

        let scenario = CoordinatedScenario {
            meta: ScenarioMeta {
                name: "test".to_string(),
                description: "test".to_string(),
                expected_iterations: None,
                expected_outcome: None,
                tags: vec![],
            },
            roles,
            expected_events: vec![],
        };

        assert!(scenario.validate().is_err());
    }

    /// Verifies expected event description generation.
    #[test]
    fn test_expected_event_description() {
        let event = ExpectedEvent::StrategySelected {
            strategy: "ONE_OFF".to_string(),
        };
        assert!(event.description().contains("ONE_OFF"));

        let event = ExpectedEvent::ToolUse {
            name: "write_file".to_string(),
        };
        assert!(event.description().contains("write_file"));
    }
}
