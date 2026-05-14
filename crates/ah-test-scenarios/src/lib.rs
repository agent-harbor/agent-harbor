// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Scenario model and loader for TUI tests
//!
//! This crate provides a structured format for defining TUI test scenarios
//! that can be executed against the AgentSessionViewModel with deterministic
//! time control and golden file comparison.

use ah_rest_api_contract::*;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use thiserror::Error;

/// Terminal dimensions for the scenario
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScenarioTerminal {
    pub width: Option<u16>,
    pub height: Option<u16>,
}

impl Default for ScenarioTerminal {
    fn default() -> Self {
        Self {
            width: Some(100),
            height: Some(30),
        }
    }
}

/// Assertion on ViewModel state
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VmAssertion {
    /// Assert the number of activity rows
    ActivityRowCount(usize),

    /// Assert focus state
    Focus(String),

    /// Assert selected index
    Selected(Option<usize>),

    /// Assert a specific activity row exists with given properties
    ActivityRow {
        index: usize,
        #[serde(default)]
        row_type: Option<String>,
        #[serde(default)]
        contains_text: Option<String>,
        #[serde(default)]
        status: Option<String>,
    },

    /// Assert hero card properties
    HeroCard {
        #[serde(default)]
        visible: Option<bool>,
        #[serde(default)]
        title_contains: Option<String>,
    },

    /// Assert token usage
    TokenUsage {
        #[serde(default)]
        input_min: Option<u64>,
        #[serde(default)]
        output_min: Option<u64>,
    },

    /// Assert that buffer contains text at position
    BufferContains {
        text: String,
        #[serde(default)]
        at_line: Option<u16>,
    },

    /// Assert buffer does NOT contain text
    BufferNotContains(String),

    /// Custom expression (for extensibility)
    Custom(HashMap<String, serde_json::Value>),
}

/// A single step in a scenario
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Step {
    /// Advance fake time by milliseconds
    AdvanceMs { ms: u64 },

    /// Simulate a key press
    Key {
        key: String,
        #[serde(default)]
        modifiers: Option<Vec<String>>,
    },

    /// Inject an SSE event
    Sse { event: Box<SessionEvent> },

    /// Assert ViewModel state (legacy simple form)
    AssertVm {
        #[serde(default)]
        focus: Option<String>,
        #[serde(default)]
        selected: Option<usize>,
    },

    /// Assert with full assertion DSL
    Assert { assertions: Vec<VmAssertion> },

    /// Take a snapshot and compare to golden file
    Snapshot { name: String },

    /// Wait for a condition (useful for async operations in tests)
    WaitFor {
        condition: String,
        #[serde(default = "default_timeout_ms")]
        timeout_ms: u64,
    },

    /// Add a comment/description (no-op, for documentation)
    Comment { text: String },
}

fn default_timeout_ms() -> u64 {
    1000
}

/// A complete test scenario
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Scenario {
    /// Unique name for the scenario
    pub name: String,

    /// Optional description
    #[serde(default)]
    pub description: Option<String>,

    /// Terminal dimensions
    #[serde(default)]
    pub terminal: Option<ScenarioTerminal>,

    /// Ordered list of steps to execute
    pub steps: Vec<Step>,

    /// Optional tags for filtering scenarios
    #[serde(default)]
    pub tags: Vec<String>,
}

/// Errors that can occur during scenario loading or execution
#[derive(Debug, Error)]
pub enum ScenarioError {
    #[error("Failed to parse scenario JSON: {0}")]
    JsonParse(#[from] serde_json::Error),

    #[error("Failed to parse scenario YAML: {0}")]
    YamlParse(String),

    #[error("Invalid scenario: {0}")]
    Validation(String),

    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Step execution failed at step {step_index}: {message}")]
    StepExecution { step_index: usize, message: String },

    #[error("Assertion failed: {0}")]
    AssertionFailed(String),

    #[error(
        "Golden file mismatch for '{name}': expected {expected_lines} lines, got {actual_lines}"
    )]
    GoldenMismatch {
        name: String,
        expected_lines: usize,
        actual_lines: usize,
    },
}

impl Scenario {
    /// Parse a scenario from JSON string
    pub fn from_json_str(json: &str) -> Result<Self, ScenarioError> {
        let scenario: Self = serde_json::from_str(json)?;
        scenario.validate()?;
        Ok(scenario)
    }

    /// Parse a scenario from a file (JSON or YAML based on extension)
    pub fn from_file(path: &std::path::Path) -> Result<Self, ScenarioError> {
        let content = std::fs::read_to_string(path)?;
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");

        match ext {
            "json" => Self::from_json_str(&content),
            "yaml" | "yml" => Self::from_yaml_str(&content),
            _ => Self::from_json_str(&content), // Default to JSON
        }
    }

    /// Parse a scenario from YAML string
    pub fn from_yaml_str(_yaml: &str) -> Result<Self, ScenarioError> {
        // For now, convert YAML to JSON and parse
        // In future, add serde_yaml dependency
        Err(ScenarioError::YamlParse(
            "YAML parsing not yet implemented - use JSON format".to_string(),
        ))
    }

    /// Validate the scenario for consistency
    pub fn validate(&self) -> Result<(), ScenarioError> {
        if self.name.is_empty() {
            return Err(ScenarioError::Validation(
                "Scenario name cannot be empty".to_string(),
            ));
        }

        if self.steps.is_empty() {
            return Err(ScenarioError::Validation(
                "Scenario must have at least one step".to_string(),
            ));
        }

        // Validate each step
        for (i, step) in self.steps.iter().enumerate() {
            self.validate_step(i, step)?;
        }

        Ok(())
    }

    fn validate_step(&self, index: usize, step: &Step) -> Result<(), ScenarioError> {
        match step {
            Step::Key { key, .. } if key.is_empty() => {
                return Err(ScenarioError::Validation(format!(
                    "Step {}: Key cannot be empty",
                    index
                )));
            }
            Step::Snapshot { name } if name.is_empty() => {
                return Err(ScenarioError::Validation(format!(
                    "Step {}: Snapshot name cannot be empty",
                    index
                )));
            }
            _ => {}
        }
        Ok(())
    }

    /// Get terminal dimensions with defaults
    pub fn terminal_size(&self) -> (u16, u16) {
        self.terminal
            .as_ref()
            .map(|t| (t.width.unwrap_or(100), t.height.unwrap_or(30)))
            .unwrap_or((100, 30))
    }
}

/// Builder for creating scenarios programmatically
#[derive(Debug, Default)]
pub struct ScenarioBuilder {
    name: String,
    description: Option<String>,
    terminal: Option<ScenarioTerminal>,
    steps: Vec<Step>,
    tags: Vec<String>,
}

impl ScenarioBuilder {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ..Default::default()
        }
    }

    pub fn description(mut self, desc: impl Into<String>) -> Self {
        self.description = Some(desc.into());
        self
    }

    pub fn terminal(mut self, width: u16, height: u16) -> Self {
        self.terminal = Some(ScenarioTerminal {
            width: Some(width),
            height: Some(height),
        });
        self
    }

    pub fn tag(mut self, tag: impl Into<String>) -> Self {
        self.tags.push(tag.into());
        self
    }

    pub fn step(mut self, step: Step) -> Self {
        self.steps.push(step);
        self
    }

    pub fn advance_ms(self, ms: u64) -> Self {
        self.step(Step::AdvanceMs { ms })
    }

    pub fn key(self, key: impl Into<String>) -> Self {
        self.step(Step::Key {
            key: key.into(),
            modifiers: None,
        })
    }

    pub fn key_with_modifiers(self, key: impl Into<String>, modifiers: Vec<String>) -> Self {
        self.step(Step::Key {
            key: key.into(),
            modifiers: Some(modifiers),
        })
    }

    pub fn sse(self, event: SessionEvent) -> Self {
        self.step(Step::Sse {
            event: Box::new(event),
        })
    }

    pub fn assert(self, assertions: Vec<VmAssertion>) -> Self {
        self.step(Step::Assert { assertions })
    }

    pub fn assert_activity_count(self, count: usize) -> Self {
        self.assert(vec![VmAssertion::ActivityRowCount(count)])
    }

    pub fn snapshot(self, name: impl Into<String>) -> Self {
        self.step(Step::Snapshot { name: name.into() })
    }

    pub fn comment(self, text: impl Into<String>) -> Self {
        self.step(Step::Comment { text: text.into() })
    }

    pub fn build(self) -> Result<Scenario, ScenarioError> {
        let scenario = Scenario {
            name: self.name,
            description: self.description,
            terminal: self.terminal,
            steps: self.steps,
            tags: self.tags,
        };
        scenario.validate()?;
        Ok(scenario)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_minimal_scenario() {
        let json = r#"{
            "name": "minimal",
            "steps": [{"type": "advanceMs", "ms": 100}]
        }"#;

        let scenario = Scenario::from_json_str(json).unwrap();
        assert_eq!(scenario.name, "minimal");
        assert_eq!(scenario.steps.len(), 1);
    }

    #[test]
    fn test_parse_full_scenario() {
        let json = r#"{
            "name": "command_flow",
            "description": "Tests command execution flow",
            "terminal": {"width": 120, "height": 40},
            "tags": ["command", "happy-path"],
            "steps": [
                {"type": "advanceMs", "ms": 50},
                {"type": "key", "key": "Enter"},
                {"type": "snapshot", "name": "initial"}
            ]
        }"#;

        let scenario = Scenario::from_json_str(json).unwrap();
        assert_eq!(scenario.name, "command_flow");
        assert_eq!(scenario.terminal_size(), (120, 40));
        assert_eq!(scenario.tags.len(), 2);
    }

    #[test]
    fn test_parse_assertions() {
        let json = r#"{
            "name": "with_assertions",
            "steps": [
                {
                    "type": "assert",
                    "assertions": [
                        {"activity_row_count": 3},
                        {"buffer_contains": {"text": "Hello"}}
                    ]
                }
            ]
        }"#;

        let scenario = Scenario::from_json_str(json).unwrap();
        if let Step::Assert { assertions } = &scenario.steps[0] {
            assert_eq!(assertions.len(), 2);
        } else {
            panic!("Expected Assert step");
        }
    }

    #[test]
    fn test_scenario_builder() {
        let scenario = ScenarioBuilder::new("builder_test")
            .description("Built with builder")
            .terminal(80, 24)
            .tag("unit-test")
            .advance_ms(100)
            .key("Down")
            .assert_activity_count(1)
            .snapshot("final")
            .build()
            .unwrap();

        assert_eq!(scenario.name, "builder_test");
        assert_eq!(scenario.terminal_size(), (80, 24));
        assert_eq!(scenario.steps.len(), 4);
    }

    #[test]
    fn test_validation_empty_name() {
        let json = r#"{"name": "", "steps": [{"type": "advanceMs", "ms": 100}]}"#;
        let result = Scenario::from_json_str(json);
        assert!(result.is_err());
    }

    #[test]
    fn test_validation_empty_steps() {
        let json = r#"{"name": "empty", "steps": []}"#;
        let result = Scenario::from_json_str(json);
        assert!(result.is_err());
    }
}
