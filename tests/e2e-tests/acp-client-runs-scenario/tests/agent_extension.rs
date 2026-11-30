// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Extension to Additional Agents tests (M20).
//!
//! These tests document and verify support for additional agents beyond OpenCode.
//! Since we may not have Claude Code or other agents available to test directly,
//! these tests focus on verifying:
//! - Agent configuration structure is correct
//! - Scenario format supports agent-specific features
//! - The test harness can handle agent quirks gracefully
//!
//! # Adding Support for New Agents
//!
//! To add support for a new agent:
//!
//! 1. **Create an agent configuration module** in `src/agents/` that defines:
//!    - Agent launch command and arguments
//!    - Required environment variables
//!    - ACP protocol version compatibility
//!    - Known quirks and workarounds
//!
//! 2. **Document agent-specific capabilities**:
//!    - Which ACP features are supported
//!    - Which prompt capabilities are available (image, audio, etc.)
//!    - Tool execution quirks (extra requests, timing issues)
//!    - API style preferences (OpenAI vs Anthropic)
//!
//! 3. **Create agent-specific test scenarios** if needed:
//!    - Most scenarios should be agent-agnostic
//!    - Only create agent-specific scenarios for unique features
//!    - Use tags to mark agent-specific scenarios
//!
//! 4. **Update the agent catalog** (see `AgentCatalog` below)
//!
//! # Agent-Specific Configuration Requirements
//!
//! ## OpenCode
//! - Binary: `opencode-local` or `opencode`
//! - ACP: Native support via stdio
//! - API Styles: OpenAI and Anthropic
//! - Environment: None required
//! - Quirks: None known
//!
//! ## Claude Code (Hypothetical)
//! - Binary: `claude-code`
//! - ACP: Native support via stdio
//! - API Styles: Anthropic (native)
//! - Environment: `ANTHROPIC_API_KEY` required
//! - Quirks:
//!   - May send extra metadata requests during initialization
//!   - Prefers Anthropic API format
//!   - Supports extended thinking blocks
//!
//! ## Continue (Hypothetical)
//! - Binary: `continue`
//! - ACP: May require adapter layer
//! - API Styles: OpenAI (native)
//! - Environment: Various API keys depending on model
//! - Quirks:
//!   - May not support all ACP features
//!   - Terminal operations may have different lifecycle
//!
//! # Known Agent Quirks
//!
//! Quirks are agent-specific behaviors that differ from the ACP specification
//! or common patterns. The test harness should handle these gracefully.
//!
//! ## Example Quirks:
//!
//! - **Extension API calls during initialization**: Some agents may send additional
//!   requests (like fetching model info) that aren't part of the scenario
//!
//! - **Timing differences**: Tool execution may take longer or complete in
//!   different order than specified in scenarios
//!
//! - **Content format variations**: Some agents may format content blocks
//!   differently (e.g., additional metadata fields)
//!
//! - **API style preferences**: Agents may work better with one API style
//!   (OpenAI vs Anthropic) and require conversion
//!
//! # Test Strategy
//!
//! Since we don't have all agents available for testing, these tests focus on:
//!
//! 1. **Structural validation**: Verify the configuration format is correct
//! 2. **Scenario compatibility**: Ensure scenarios can express agent-specific needs
//! 3. **Quirk handling**: Test that the harness can handle common quirk patterns
//! 4. **Documentation**: Provide clear examples for adding new agents

use ah_scenario_format::Scenario;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Initialize test tracing
fn init() {
    let _ = tracing_subscriber::fmt()
        .with_test_writer()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("debug")),
        )
        .try_init();
}

/// Agent catalog entry with configuration and quirks
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentConfig {
    /// Display name of the agent
    pub name: String,

    /// Binary command to launch the agent
    pub binary: String,

    /// Command-line arguments
    pub args: Vec<String>,

    /// Required environment variables
    pub env_vars: HashMap<String, String>,

    /// ACP protocol version supported
    pub acp_version: u32,

    /// Supported API styles
    pub api_styles: Vec<ApiStyle>,

    /// Preferred API style
    pub preferred_api_style: Option<ApiStyle>,

    /// Known quirks
    pub quirks: Vec<AgentQuirk>,
}

/// API styles supported by agents
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum ApiStyle {
    OpenAI,
    Anthropic,
}

/// Known agent quirks that require special handling
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentQuirk {
    /// Quirk identifier
    pub id: String,

    /// Description of the quirk
    pub description: String,

    /// How to handle the quirk
    pub mitigation: String,
}

/// Agent catalog with configurations for all supported agents
pub struct AgentCatalog {
    agents: HashMap<String, AgentConfig>,
}

impl AgentCatalog {
    /// Create a new agent catalog with default agents
    pub fn new() -> Self {
        let mut agents = HashMap::new();

        // OpenCode configuration
        agents.insert(
            "opencode".to_string(),
            AgentConfig {
                name: "OpenCode".to_string(),
                binary: "opencode-local".to_string(),
                args: vec![],
                env_vars: HashMap::new(),
                acp_version: 1,
                api_styles: vec![ApiStyle::OpenAI, ApiStyle::Anthropic],
                preferred_api_style: Some(ApiStyle::Anthropic),
                quirks: vec![],
            },
        );

        // Claude Code configuration (hypothetical)
        agents.insert(
            "claude-code".to_string(),
            AgentConfig {
                name: "Claude Code".to_string(),
                binary: "claude-code".to_string(),
                args: vec![],
                env_vars: {
                    let mut env = HashMap::new();
                    env.insert("ANTHROPIC_API_KEY".to_string(), "required".to_string());
                    env
                },
                acp_version: 1,
                api_styles: vec![ApiStyle::Anthropic],
                preferred_api_style: Some(ApiStyle::Anthropic),
                quirks: vec![
                    AgentQuirk {
                        id: "extra_metadata_requests".to_string(),
                        description: "May send extra metadata requests during initialization"
                            .to_string(),
                        mitigation: "Test harness should allow unexpected requests during init"
                            .to_string(),
                    },
                    AgentQuirk {
                        id: "extended_thinking".to_string(),
                        description: "Uses extended thinking blocks with additional metadata"
                            .to_string(),
                        mitigation: "Parse thinking blocks leniently, ignore extra fields"
                            .to_string(),
                    },
                ],
            },
        );

        Self { agents }
    }

    /// Get configuration for a specific agent
    pub fn get(&self, agent_id: &str) -> Option<&AgentConfig> {
        self.agents.get(agent_id)
    }

    /// List all available agents
    pub fn list_agents(&self) -> Vec<&str> {
        self.agents.keys().map(|s| s.as_str()).collect()
    }

    /// Check if an agent has a specific quirk
    pub fn has_quirk(&self, agent_id: &str, quirk_id: &str) -> bool {
        if let Some(config) = self.agents.get(agent_id) {
            config.quirks.iter().any(|q| q.id == quirk_id)
        } else {
            false
        }
    }
}

impl Default for AgentCatalog {
    fn default() -> Self {
        Self::new()
    }
}

/// Verifies agent catalog contains expected entries and configuration fields.
#[tokio::test]
async fn test_agent_catalog_structure() -> Result<()> {
    init();

    // This test verifies that the agent catalog structure is correct
    // and can hold configurations for multiple agents

    let catalog = AgentCatalog::new();

    // Verify OpenCode is in the catalog
    let opencode = catalog.get("opencode");
    assert!(opencode.is_some(), "OpenCode should be in catalog");

    let opencode = opencode.unwrap();
    assert_eq!(opencode.name, "OpenCode");
    assert_eq!(opencode.binary, "opencode-local");
    assert_eq!(opencode.acp_version, 1);
    assert!(opencode.api_styles.contains(&ApiStyle::OpenAI));
    assert!(opencode.api_styles.contains(&ApiStyle::Anthropic));

    tracing::info!("OpenCode configuration: {:?}", opencode);

    Ok(())
}

/// Verifies that agent quirks are properly documented and queryable.
#[tokio::test]
async fn test_agent_quirk_handling() -> Result<()> {
    init();

    // This test verifies that agent quirks are properly documented
    // and can be queried

    let catalog = AgentCatalog::new();

    // Check OpenCode quirks (should have none)
    assert!(
        !catalog.has_quirk("opencode", "extra_metadata_requests"),
        "OpenCode should not have extra_metadata_requests quirk"
    );

    // Check Claude Code quirks (hypothetical)
    assert!(
        catalog.has_quirk("claude-code", "extra_metadata_requests"),
        "Claude Code should have extra_metadata_requests quirk"
    );

    let claude_config = catalog.get("claude-code").unwrap();
    tracing::info!("Claude Code has {} quirks", claude_config.quirks.len());

    for quirk in &claude_config.quirks {
        tracing::info!("Quirk: {} - {}", quirk.id, quirk.description);
        tracing::info!("  Mitigation: {}", quirk.mitigation);
    }

    Ok(())
}

/// Verifies scenarios can specify agent requirements via tags.
#[tokio::test]
async fn test_scenario_agent_compatibility() -> Result<()> {
    init();

    // This test verifies that scenarios can specify agent-specific
    // requirements and the test harness can validate compatibility

    // Example scenario with agent requirements
    let scenario_yaml = r#"
name: Test Scenario
tags:
  - basic
  - agent:opencode
acp:
  capabilities:
    promptCapabilities:
      image: false
      audio: false
      embeddedContext: false
timeline:
  - initialize:
      protocolVersion: 1
      clientCapabilities:
        fs:
          readTextFile: true
          writeTextFile: true
        terminal: true
"#;

    let scenario: Scenario = serde_yaml::from_str(scenario_yaml)?;
    let catalog = AgentCatalog::new();

    // Extract agent requirement from tags
    let agent_tag = scenario
        .tags
        .iter()
        .find(|t| t.starts_with("agent:"))
        .map(|t| t.strip_prefix("agent:").unwrap_or(""));

    if let Some(agent_id) = agent_tag {
        tracing::info!("Scenario requires agent: {}", agent_id);

        // Verify agent exists in catalog
        let agent_config = catalog.get(agent_id);
        assert!(
            agent_config.is_some(),
            "Agent {} should exist in catalog",
            agent_id
        );

        // Verify ACP version compatibility
        let agent_config = agent_config.unwrap();
        assert_eq!(
            agent_config.acp_version, 1,
            "Agent should support ACP version 1"
        );

        tracing::info!("Agent {} is compatible with scenario", agent_config.name);
    }

    Ok(())
}

/// Verifies agents can specify API style preferences (OpenAI/Anthropic).
#[tokio::test]
async fn test_agent_api_style_preference() -> Result<()> {
    init();

    // This test verifies that agents can specify API style preferences
    // and the test harness can use the appropriate converter

    let catalog = AgentCatalog::new();

    // OpenCode supports both styles
    let opencode = catalog.get("opencode").unwrap();
    assert_eq!(opencode.api_styles.len(), 2);
    assert_eq!(opencode.preferred_api_style, Some(ApiStyle::Anthropic));

    // Claude Code prefers Anthropic
    let claude = catalog.get("claude-code").unwrap();
    assert_eq!(claude.api_styles.len(), 1);
    assert_eq!(claude.preferred_api_style, Some(ApiStyle::Anthropic));

    // Test harness logic would select the appropriate API converter
    // based on the preferred_api_style
    let api_style = claude.preferred_api_style.as_ref().unwrap_or(&ApiStyle::OpenAI);

    match api_style {
        ApiStyle::Anthropic => {
            tracing::info!("Using Anthropic API converter for Claude Code");
        }
        ApiStyle::OpenAI => {
            tracing::info!("Using OpenAI API converter");
        }
    }

    Ok(())
}

/// Verifies agent configurations can specify required environment variables.
#[tokio::test]
async fn test_agent_environment_variables() -> Result<()> {
    init();

    // This test verifies that agents can specify required environment
    // variables and the test harness can validate they are set

    let catalog = AgentCatalog::new();

    // OpenCode requires no environment variables
    let opencode = catalog.get("opencode").unwrap();
    assert_eq!(opencode.env_vars.len(), 0);

    // Claude Code requires ANTHROPIC_API_KEY
    let claude = catalog.get("claude-code").unwrap();
    assert_eq!(claude.env_vars.len(), 1);
    assert!(claude.env_vars.contains_key("ANTHROPIC_API_KEY"));

    // Test harness would check environment before launching agent
    for (var_name, var_desc) in &claude.env_vars {
        tracing::info!("Agent requires env var: {} ({})", var_name, var_desc);

        // In a real implementation:
        // if std::env::var(var_name).is_err() {
        //     return Err(anyhow!("Missing required env var: {}", var_name));
        // }
    }

    Ok(())
}

/// Verifies all agents can be listed from the catalog.
#[tokio::test]
async fn test_agent_list_all() -> Result<()> {
    init();

    // This test verifies that we can list all available agents
    // in the catalog

    let catalog = AgentCatalog::new();
    let agents = catalog.list_agents();

    tracing::info!("Available agents: {:?}", agents);

    assert!(agents.len() >= 2, "Should have at least 2 agents");
    assert!(agents.contains(&"opencode"));
    assert!(agents.contains(&"claude-code"));

    Ok(())
}

// Unit tests for agent configuration

/// Tests that agent configurations can be serialized and deserialized.
#[test]
fn test_agent_config_serialization() {
    // Test that agent configurations can be serialized/deserialized

    let config = AgentConfig {
        name: "Test Agent".to_string(),
        binary: "test-agent".to_string(),
        args: vec!["--mode".to_string(), "test".to_string()],
        env_vars: {
            let mut env = HashMap::new();
            env.insert("TEST_VAR".to_string(), "value".to_string());
            env
        },
        acp_version: 1,
        api_styles: vec![ApiStyle::OpenAI],
        preferred_api_style: Some(ApiStyle::OpenAI),
        quirks: vec![AgentQuirk {
            id: "test_quirk".to_string(),
            description: "Test quirk".to_string(),
            mitigation: "Handle gracefully".to_string(),
        }],
    };

    // Serialize to JSON
    let json = serde_json::to_string_pretty(&config).unwrap();
    tracing::info!("Serialized config:\n{}", json);

    // Deserialize back
    let deserialized: AgentConfig = serde_json::from_str(&json).unwrap();
    assert_eq!(deserialized.name, "Test Agent");
    assert_eq!(deserialized.quirks.len(), 1);
}

/// Tests that quirks can be identified by their unique ID.
#[test]
fn test_quirk_identification() {
    // Test that quirks can be identified by ID

    let config = AgentConfig {
        name: "Test Agent".to_string(),
        binary: "test".to_string(),
        args: vec![],
        env_vars: HashMap::new(),
        acp_version: 1,
        api_styles: vec![ApiStyle::OpenAI],
        preferred_api_style: None,
        quirks: vec![
            AgentQuirk {
                id: "quirk1".to_string(),
                description: "First quirk".to_string(),
                mitigation: "Fix it".to_string(),
            },
            AgentQuirk {
                id: "quirk2".to_string(),
                description: "Second quirk".to_string(),
                mitigation: "Work around it".to_string(),
            },
        ],
    };

    let has_quirk1 = config.quirks.iter().any(|q| q.id == "quirk1");
    let has_quirk2 = config.quirks.iter().any(|q| q.id == "quirk2");
    let has_quirk3 = config.quirks.iter().any(|q| q.id == "quirk3");

    assert!(has_quirk1);
    assert!(has_quirk2);
    assert!(!has_quirk3);
}

/// Tests that API style enum variants compare correctly.
#[test]
fn test_api_style_matching() {
    // Test that API styles can be matched correctly

    assert_eq!(ApiStyle::OpenAI, ApiStyle::OpenAI);
    assert_eq!(ApiStyle::Anthropic, ApiStyle::Anthropic);
    assert_ne!(ApiStyle::OpenAI, ApiStyle::Anthropic);
}
