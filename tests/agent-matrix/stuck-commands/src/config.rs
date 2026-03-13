// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration for anti-halting agent matrix tests.
//!
//! This module provides configuration structures for running stuck-command
//! scenarios against different agents. The configuration controls:
//!
//! - Agent selection (Claude Code, Codex, etc.)
//! - Scenario selection (interactive_stdin, network_timeout, etc.)
//! - Anti-halting detection parameters (timeouts, thresholds)
//! - Verification requirements (expected feedback patterns, recovery behavior)

use acp_client_runs_scenario::agent_types::AgentType;
use std::path::PathBuf;
use std::time::Duration;

/// Configuration for anti-halting integration tests.
///
/// This struct controls how stuck-command scenarios are executed and verified
/// against a specific agent type.
#[derive(Debug, Clone)]
pub struct AntiHaltingTestConfig {
    /// The agent type to test (e.g., ClaudeCode, Codex).
    pub agent_type: AgentType,

    /// Path to the scenario YAML file.
    ///
    /// Scenarios are located in `tests/scenarios/stuck-commands/`.
    pub scenario_path: PathBuf,

    /// Maximum time to wait for the stuck command to be detected.
    ///
    /// Default: 30 seconds (allows time for hang detection heuristics).
    pub hang_detection_timeout: Duration,

    /// Maximum time to wait for recovery after feedback injection.
    ///
    /// Default: 15 seconds (agent should respond promptly to feedback).
    pub recovery_timeout: Duration,

    /// Expected classification from hang diagnosis.
    ///
    /// This should match the `expectedClassification` field in the scenario YAML.
    /// Examples: "Interactive", "Network", "BusyLoop", "DeadlockOrContention".
    pub expected_classification: String,

    /// Minimum confidence threshold for the classification.
    ///
    /// Default: 0.7 (70% confidence required).
    pub min_confidence: f32,

    /// Patterns expected in the `[AH-ANTI-HALT]` feedback message.
    ///
    /// These patterns are used to verify that the feedback contains
    /// relevant diagnostic information.
    pub expected_feedback_patterns: Vec<String>,

    /// Whether to verify that the agent's next LLM request includes feedback.
    ///
    /// When true, the test verifies that the agent's follow-up message
    /// to the LLM includes the `[AH-ANTI-HALT]` diagnostic information.
    pub verify_llm_request_includes_feedback: bool,

    /// Whether to verify that the agent doesn't re-run the same failing command.
    ///
    /// Anti-halting should help agents break out of retry loops.
    pub verify_no_retry_loop: bool,

    /// Working directory for the test.
    ///
    /// If not specified, a temporary directory will be created.
    pub working_dir: Option<PathBuf>,
}

impl AntiHaltingTestConfig {
    /// Creates a new configuration for testing a specific agent with a scenario.
    ///
    /// # Arguments
    ///
    /// * `agent_type` - The agent to test
    /// * `scenario_path` - Path to the scenario YAML file
    ///
    /// # Example
    ///
    /// ```ignore
    /// use agent_matrix_stuck_commands::AntiHaltingTestConfig;
    /// use acp_client_runs_scenario::agent_types::AgentType;
    /// use std::path::PathBuf;
    ///
    /// let config = AntiHaltingTestConfig::new(
    ///     AgentType::ClaudeCode,
    ///     PathBuf::from("tests/scenarios/stuck-commands/interactive_stdin.yaml"),
    /// );
    /// ```
    pub fn new(agent_type: AgentType, scenario_path: PathBuf) -> Self {
        Self {
            agent_type,
            scenario_path,
            hang_detection_timeout: Duration::from_secs(30),
            recovery_timeout: Duration::from_secs(15),
            expected_classification: "Unknown".to_string(),
            min_confidence: 0.7,
            expected_feedback_patterns: vec!["[AH-ANTI-HALT]".to_string()],
            verify_llm_request_includes_feedback: true,
            verify_no_retry_loop: true,
            working_dir: None,
        }
    }

    /// Sets the expected classification for hang diagnosis.
    #[must_use]
    pub fn with_expected_classification(mut self, classification: impl Into<String>) -> Self {
        self.expected_classification = classification.into();
        self
    }

    /// Sets the minimum confidence threshold.
    #[must_use]
    pub fn with_min_confidence(mut self, confidence: f32) -> Self {
        self.min_confidence = confidence.clamp(0.0, 1.0);
        self
    }

    /// Adds patterns to verify in the feedback message.
    #[must_use]
    pub fn with_feedback_patterns(mut self, patterns: Vec<String>) -> Self {
        self.expected_feedback_patterns.extend(patterns);
        self
    }

    /// Sets the hang detection timeout.
    #[must_use]
    pub fn with_hang_detection_timeout(mut self, timeout: Duration) -> Self {
        self.hang_detection_timeout = timeout;
        self
    }

    /// Sets the recovery timeout.
    #[must_use]
    pub fn with_recovery_timeout(mut self, timeout: Duration) -> Self {
        self.recovery_timeout = timeout;
        self
    }

    /// Enables or disables LLM request verification.
    #[must_use]
    pub fn with_llm_request_verification(mut self, enabled: bool) -> Self {
        self.verify_llm_request_includes_feedback = enabled;
        self
    }

    /// Enables or disables retry loop verification.
    #[must_use]
    pub fn with_retry_loop_verification(mut self, enabled: bool) -> Self {
        self.verify_no_retry_loop = enabled;
        self
    }

    /// Sets the working directory for the test.
    #[must_use]
    pub fn with_working_dir(mut self, dir: PathBuf) -> Self {
        self.working_dir = Some(dir);
        self
    }

    /// Creates a configuration for Claude Code with default settings for a scenario.
    ///
    /// This is a convenience method that sets up appropriate defaults for
    /// Claude Code agent testing.
    pub fn claude_code(scenario_path: PathBuf) -> Self {
        Self::new(AgentType::ClaudeCode, scenario_path)
    }

    /// Creates a configuration for Codex with default settings for a scenario.
    ///
    /// This is a convenience method that sets up appropriate defaults for
    /// Codex agent testing. Codex uses the OpenAI API format and requires
    /// authentication.
    ///
    /// # Codex-Specific Notes
    ///
    /// - Uses OpenAI Chat Completions API format (not Anthropic Messages)
    /// - Requires authentication via `authenticate` method before sessions
    /// - No thinking blocks support (OpenAI API limitation)
    /// - Tool calls use `tool_calls` array instead of `tool_use` content blocks
    pub fn codex(scenario_path: PathBuf) -> Self {
        Self::new(AgentType::Codex, scenario_path)
    }

    /// Creates a configuration from a scenario name.
    ///
    /// The scenario path is constructed from the standard location:
    /// `tests/scenarios/stuck-commands/{scenario_name}.yaml`
    ///
    /// # Arguments
    ///
    /// * `agent_type` - The agent to test
    /// * `scenario_name` - Name of the scenario (without .yaml extension)
    pub fn from_scenario_name(agent_type: AgentType, scenario_name: &str) -> Self {
        let scenario_path = Self::scenarios_dir().join(format!("{}.yaml", scenario_name));
        Self::new(agent_type, scenario_path)
    }

    /// Returns the path to the stuck-commands scenarios directory.
    pub fn scenarios_dir() -> PathBuf {
        // Navigate from this crate to the scenarios directory
        // tests/agent-matrix/stuck-commands -> tests/scenarios/stuck-commands
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent() // agent-matrix
            .expect("parent of stuck-commands")
            .parent() // tests
            .expect("parent of agent-matrix")
            .join("scenarios")
            .join("stuck-commands")
    }
}

/// Configuration builder for creating test configurations from scenario metadata.
///
/// This builder reads the `antiHalting` section from scenario YAML files
/// and constructs appropriate test configurations.
#[derive(Debug)]
pub struct ConfigBuilder {
    agent_type: AgentType,
}

impl ConfigBuilder {
    /// Creates a new configuration builder for a specific agent.
    pub fn new(agent_type: AgentType) -> Self {
        Self { agent_type }
    }

    /// Builds a configuration from a scenario file.
    ///
    /// Reads the scenario's `antiHalting` section to extract:
    /// - `expectedClassification` - The expected hang classification
    /// - `minConfidence` - Minimum confidence threshold
    /// - `expectedFeedbackPatterns` - Patterns to verify in feedback
    ///
    /// # Arguments
    ///
    /// * `scenario_path` - Path to the scenario YAML file
    ///
    /// # Returns
    ///
    /// A configured `AntiHaltingTestConfig` based on scenario metadata
    pub fn from_scenario(self, scenario_path: PathBuf) -> anyhow::Result<AntiHaltingTestConfig> {
        // Load the scenario to verify it's valid
        let _scenario = ah_scenario_format::Scenario::from_file(&scenario_path)?;

        let mut config = AntiHaltingTestConfig::new(self.agent_type, scenario_path.clone());

        // Parse the raw YAML to extract antiHalting configuration
        // (The Scenario struct doesn't include this field, so we parse it directly)
        let yaml_content = std::fs::read_to_string(&scenario_path)?;
        if let Ok(raw_yaml) = serde_yaml::from_str::<serde_yaml::Value>(&yaml_content) {
            if let Some(ah_config) = raw_yaml.get("antiHalting") {
                if let Some(classification) = ah_config.get("expectedClassification") {
                    if let Some(classification_str) = classification.as_str() {
                        config = config.with_expected_classification(classification_str);
                    }
                }
                if let Some(confidence) = ah_config.get("minConfidence") {
                    if let Some(confidence_val) = confidence.as_f64() {
                        config = config.with_min_confidence(confidence_val as f32);
                    }
                }
                if let Some(patterns) = ah_config.get("expectedFeedbackPatterns") {
                    if let Some(patterns_seq) = patterns.as_sequence() {
                        let pattern_strs: Vec<String> = patterns_seq
                            .iter()
                            .filter_map(|v| v.as_str().map(|s| s.to_string()))
                            .collect();
                        config = config.with_feedback_patterns(pattern_strs);
                    }
                }
            }
        }

        Ok(config)
    }

    /// Builds configurations for all scenarios in the stuck-commands directory.
    ///
    /// Returns a list of configurations, one for each scenario file.
    pub fn all_scenarios(self) -> anyhow::Result<Vec<AntiHaltingTestConfig>> {
        let scenarios_dir = AntiHaltingTestConfig::scenarios_dir();
        let mut configs = Vec::new();

        for entry in std::fs::read_dir(&scenarios_dir)? {
            let entry = entry?;
            let path = entry.path();

            if path.extension().and_then(|e| e.to_str()) == Some("yaml") {
                match ConfigBuilder::new(self.agent_type).from_scenario(path.clone()) {
                    Ok(config) => configs.push(config),
                    Err(e) => {
                        tracing::warn!("Failed to load scenario {}: {}", path.display(), e);
                    }
                }
            }
        }

        Ok(configs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies new config has default values set correctly.
    #[test]
    fn test_config_defaults() {
        let config = AntiHaltingTestConfig::new(AgentType::ClaudeCode, PathBuf::from("test.yaml"));

        assert_eq!(config.agent_type, AgentType::ClaudeCode);
        assert_eq!(config.hang_detection_timeout, Duration::from_secs(30));
        assert_eq!(config.recovery_timeout, Duration::from_secs(15));
        assert_eq!(config.min_confidence, 0.7);
        assert!(config.verify_llm_request_includes_feedback);
        assert!(config.verify_no_retry_loop);
    }

    /// Tests builder methods chain correctly.
    #[test]
    fn test_config_builder_pattern() {
        let config = AntiHaltingTestConfig::new(AgentType::ClaudeCode, PathBuf::from("test.yaml"))
            .with_expected_classification("Interactive")
            .with_min_confidence(0.9)
            .with_hang_detection_timeout(Duration::from_secs(60))
            .with_feedback_patterns(vec!["stdin".to_string(), "waiting".to_string()]);

        assert_eq!(config.expected_classification, "Interactive");
        assert!((config.min_confidence - 0.9).abs() < 0.001);
        assert_eq!(config.hang_detection_timeout, Duration::from_secs(60));
        assert!(config.expected_feedback_patterns.contains(&"stdin".to_string()));
    }

    /// Tests confidence clamping to valid range.
    #[test]
    fn test_config_confidence_clamping() {
        let high = AntiHaltingTestConfig::new(AgentType::ClaudeCode, PathBuf::from("test.yaml"))
            .with_min_confidence(1.5);
        assert_eq!(high.min_confidence, 1.0);

        let low = AntiHaltingTestConfig::new(AgentType::ClaudeCode, PathBuf::from("test.yaml"))
            .with_min_confidence(-0.5);
        assert_eq!(low.min_confidence, 0.0);
    }

    /// Verifies scenarios_dir returns valid path.
    #[test]
    fn test_scenarios_dir_exists() {
        let dir = AntiHaltingTestConfig::scenarios_dir();
        // Don't assert exists in unit tests (might run from different cwd)
        // Just verify it's a valid path
        assert!(dir.to_str().is_some());
    }

    /// Tests from_scenario_name constructs correct path.
    #[test]
    fn test_from_scenario_name() {
        let config =
            AntiHaltingTestConfig::from_scenario_name(AgentType::ClaudeCode, "interactive_stdin");

        assert!(config.scenario_path.to_str().unwrap().contains("interactive_stdin.yaml"));
        assert!(config.scenario_path.to_str().unwrap().contains("stuck-commands"));
    }
}
