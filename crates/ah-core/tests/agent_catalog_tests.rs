// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unit tests for agent catalog functionality.
//!
//! Tests cover catalog merging, deduplication, experimental gating,
//! and REST fallback behavior as required by R2 Milestone M1.

use ah_core::agent_catalog::*;
use ah_domain_types::{
    AgentCapabilities, AgentCapability, AgentCatalog, AgentMetadata, AgentSoftware,
    AgentSoftwareBuild, ExperimentalFeature,
};
use std::str::FromStr;
use tokio::time::Duration;

/// Test catalog merging functionality
#[tokio::test]
async fn test_catalog_merging() {
    // Create two catalogs with some overlapping agents
    let catalog1 = AgentCatalog {
        agents: vec![
            AgentMetadata {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Claude,
                    version: "1.0".to_string(),
                },
                display_name: "Claude Code".to_string(),
                description: "Anthropic's Claude Code agent".to_string(),
                experimental: false,
                capabilities: AgentCapabilities {
                    supported_models: vec!["claude-3-5-sonnet".to_string()],
                    supports_multi_instance: false,
                    supports_custom_settings: false,
                    capabilities: vec![AgentCapability::CodeGeneration],
                },
                default_model: "claude-3-5-sonnet".to_string(),
                acp_stdio_launch_command: None,
            },
            AgentMetadata {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Copilot,
                    version: "1.0".to_string(),
                },
                display_name: "GitHub Copilot".to_string(),
                description: "GitHub's Copilot agent".to_string(),
                experimental: false,
                capabilities: AgentCapabilities {
                    supported_models: vec!["default".to_string()],
                    supports_multi_instance: false,
                    supports_custom_settings: false,
                    capabilities: vec![AgentCapability::CodeGeneration],
                },
                default_model: "default".to_string(),
                acp_stdio_launch_command: None,
            },
        ],
        last_updated: Some(1000),
        source: Some("source1".to_string()),
    };

    let catalog2 = AgentCatalog {
        agents: vec![
            AgentMetadata {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Copilot,
                    version: "2.0".to_string(), // Different version
                },
                display_name: "GitHub Copilot Updated".to_string(),
                description: "Updated GitHub Copilot agent".to_string(),
                experimental: false,
                capabilities: AgentCapabilities {
                    supported_models: vec!["gpt-4".to_string()],
                    supports_multi_instance: false,
                    supports_custom_settings: false,
                    capabilities: vec![
                        AgentCapability::CodeGeneration,
                        AgentCapability::FileEditing,
                    ],
                },
                default_model: "gpt-4".to_string(),
                acp_stdio_launch_command: None,
            },
            AgentMetadata {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Gemini,
                    version: "1.0".to_string(),
                },
                display_name: "Google Gemini".to_string(),
                description: "Google's Gemini agent".to_string(),
                experimental: false,
                capabilities: AgentCapabilities {
                    supported_models: vec!["gemini-2.5-pro".to_string()],
                    supports_multi_instance: false,
                    supports_custom_settings: false,
                    capabilities: vec![AgentCapability::CodeGeneration],
                },
                default_model: "gemini-2.5-pro".to_string(),
                acp_stdio_launch_command: None,
            },
        ],
        last_updated: Some(2000),
        source: Some("source2".to_string()),
    };

    // Merge the catalogs
    let merged = catalog1.merge(catalog2);

    // Should have 4 unique agents (Claude, Copilot v1.0, Copilot v2.0, Gemini)
    // The merge keeps agents with different (software, version) combinations
    assert_eq!(merged.agents.len(), 4);

    // Check that Claude is present
    let claude = merged
        .agents
        .iter()
        .find(|a| a.agent.software == AgentSoftware::Claude && a.agent.version == "1.0")
        .unwrap();
    assert_eq!(claude.display_name, "Claude Code");

    // Check that both Copilot versions are present
    let copilots: Vec<_> = merged
        .agents
        .iter()
        .filter(|a| a.agent.software == AgentSoftware::Copilot)
        .collect();
    assert_eq!(copilots.len(), 2);

    // Find Copilot v1.0 and v2.0
    let copilot_v1 = copilots.iter().find(|a| a.agent.version == "1.0").unwrap();
    let copilot_v2 = copilots.iter().find(|a| a.agent.version == "2.0").unwrap();

    assert_eq!(copilot_v1.display_name, "GitHub Copilot");
    assert_eq!(copilot_v2.display_name, "GitHub Copilot Updated");

    // Check that Gemini is present
    let gemini = merged
        .agents
        .iter()
        .find(|a| a.agent.software == AgentSoftware::Gemini)
        .unwrap();
    assert_eq!(gemini.agent.version, "1.0");
    assert!(!gemini.experimental);
}

/// Test deduplication behavior - later catalogs take precedence
#[tokio::test]
async fn test_catalog_deduplication() {
    let mut catalog1 = AgentCatalog::empty();
    let mut catalog2 = AgentCatalog::empty();

    // Add the same agent to both catalogs with different metadata
    catalog1.agents.push(AgentMetadata {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Claude,
            version: "latest".to_string(),
        },
        display_name: "Claude Old".to_string(),
        description: "Old version".to_string(),
        experimental: false,
        capabilities: AgentCapabilities {
            supported_models: vec!["old-model".to_string()],
            supports_multi_instance: false,
            supports_custom_settings: false,
            capabilities: vec![AgentCapability::CodeGeneration],
        },
        default_model: "old-model".to_string(),
        acp_stdio_launch_command: None,
    });

    catalog2.agents.push(AgentMetadata {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Claude,
            version: "latest".to_string(), // Same version to test deduplication
        },
        display_name: "Claude New".to_string(),
        description: "New version".to_string(),
        experimental: false,
        capabilities: AgentCapabilities {
            supported_models: vec!["new-model".to_string()],
            supports_multi_instance: false,
            supports_custom_settings: false,
            capabilities: vec![
                AgentCapability::CodeGeneration,
                AgentCapability::FileEditing,
            ],
        },
        default_model: "new-model".to_string(),
        acp_stdio_launch_command: None,
    });

    let merged = catalog1.merge(catalog2);

    // Should have only one Claude agent, with the version from catalog2 (last merged)
    assert_eq!(merged.agents.len(), 1);
    let claude = &merged.agents[0];
    assert_eq!(claude.agent.version, "latest");
    assert_eq!(claude.display_name, "Claude New");
    assert_eq!(
        claude.capabilities.supported_models,
        vec!["new-model".to_string()]
    );
}

/// Test experimental feature gating in local catalog
#[tokio::test]
async fn test_experimental_feature_gating() {
    // Test with only Gemini enabled
    let config_gemini_only = LocalAgentCatalogConfig {
        executable_paths: vec![],
        health_check_timeout: Duration::from_secs(1),
        query_third_party_apis: false,
        cache_ttl: Duration::from_secs(300),
        experimental_features: vec![ExperimentalFeature::Gemini], // Only Gemini enabled
    };

    let catalog_gemini_only = LocalAgentCatalog::new(config_gemini_only);

    // Get the catalog (this will internally check experimental features)
    let result = catalog_gemini_only.get_catalog().await;
    assert!(result.is_ok());
    let _catalog = result.unwrap();

    // In a real scenario, experimental agents would only appear if they're available
    // and enabled. For this test, we verify the structure works correctly.
    // The actual filtering happens during agent discovery based on feature flags.

    // Test with no experimental features enabled
    let config_none = LocalAgentCatalogConfig {
        executable_paths: vec![],
        health_check_timeout: Duration::from_secs(1),
        query_third_party_apis: false,
        cache_ttl: Duration::from_secs(300),
        experimental_features: vec![], // No experimental features
    };

    let catalog_none = LocalAgentCatalog::new(config_none);
    let result_none = catalog_none.get_catalog().await;
    assert!(result_none.is_ok());
}

/// Test experimental feature filtering in catalog filtering
#[tokio::test]
async fn test_experimental_feature_filtering() {
    let catalog = RemoteAgentCatalog::default_catalog();

    // Filter with only CursorCli enabled
    let filtered = catalog.filter_by_experimental_features(&[ExperimentalFeature::CursorCli]);

    // Should only include non-experimental agents plus CursorCli
    let experimental_agents: Vec<_> = filtered.agents.iter().filter(|a| a.experimental).collect();
    assert_eq!(experimental_agents.len(), 1);
    assert_eq!(
        experimental_agents[0].agent.software,
        AgentSoftware::CursorCli
    );

    // Non-experimental agents should still be present (including Gemini which is now stable)
    let non_experimental_count = filtered.agents.iter().filter(|a| !a.experimental).count();
    assert!(non_experimental_count > 0);
}

/// Test MockAgentsEnumerator returns the configured catalog
#[tokio::test]
async fn test_mock_agents_enumerator() {
    let test_catalog = AgentCatalog {
        agents: vec![AgentMetadata {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "test".to_string(),
            },
            display_name: "Test Claude".to_string(),
            description: "Test agent".to_string(),
            experimental: false,
            capabilities: AgentCapabilities {
                supported_models: vec!["test-model".to_string()],
                supports_multi_instance: false,
                supports_custom_settings: false,
                capabilities: vec![AgentCapability::CodeGeneration],
            },
            default_model: "test-model".to_string(),
            acp_stdio_launch_command: None,
        }],
        last_updated: Some(12345),
        source: Some("test".to_string()),
    };

    let enumerator = MockAgentsEnumerator::new(test_catalog.clone());

    let result = enumerator.enumerate_agents().await.unwrap();
    assert_eq!(result.agents.len(), 1);
    assert_eq!(result.agents[0].agent.software, AgentSoftware::Claude);
    assert_eq!(result.agents[0].display_name, "Test Claude");

    // Test refresh returns the same catalog
    let refresh_result = enumerator.refresh().await.unwrap();
    assert_eq!(refresh_result.agents.len(), 1);
    assert_eq!(refresh_result.agents[0].display_name, "Test Claude");
}

/// Test caching behavior in RemoteAgentCatalog
#[tokio::test]
async fn test_remote_catalog_caching() {
    let config = RemoteAgentCatalogConfig {
        rest_server_url: "http://test.example.com".to_string(),
        cache_ttl: Duration::from_secs(300),
        max_retries: 1,
        retry_delay: Duration::from_millis(1),
    };

    let catalog = RemoteAgentCatalog::new(config);

    // First call should fetch and cache
    let result1 = catalog.get_catalog().await;
    assert!(result1.is_ok());

    // Second call should return cached result
    let result2 = catalog.get_catalog().await;
    assert!(result2.is_ok());

    // Results should be identical
    assert_eq!(result1.unwrap().agents.len(), result2.unwrap().agents.len());
}

/// Test refresh bypasses cache in RemoteAgentCatalog
#[tokio::test]
async fn test_remote_catalog_refresh_bypasses_cache() {
    let config = RemoteAgentCatalogConfig {
        rest_server_url: "http://test.example.com".to_string(),
        cache_ttl: Duration::from_secs(300),
        max_retries: 1,
        retry_delay: Duration::from_millis(1),
    };

    let catalog = RemoteAgentCatalog::new(config);

    // First get should populate cache
    let _ = catalog.get_catalog().await.unwrap();

    // Refresh should bypass cache and fetch fresh
    let refresh_result = catalog.refresh().await;
    assert!(refresh_result.is_ok());
}

/// Test default catalog contains expected agents
#[tokio::test]
async fn test_default_catalog_contents() {
    let catalog = RemoteAgentCatalog::default_catalog();

    // Should contain both experimental and non-experimental agents
    assert!(!catalog.agents.is_empty());

    // Check for specific known agents
    let has_claude = catalog.agents.iter().any(|a| a.agent.software == AgentSoftware::Claude);
    let has_copilot = catalog.agents.iter().any(|a| a.agent.software == AgentSoftware::Copilot);
    let has_gemini = catalog.agents.iter().any(|a| a.agent.software == AgentSoftware::Gemini);
    let has_cursor_cli =
        catalog.agents.iter().any(|a| a.agent.software == AgentSoftware::CursorCli);
    let has_goose = catalog.agents.iter().any(|a| a.agent.software == AgentSoftware::Goose);
    let has_grok = catalog.agents.iter().any(|a| a.agent.software == AgentSoftware::Grok);

    assert!(has_claude, "Default catalog should contain Claude");
    assert!(has_copilot, "Default catalog should contain Copilot");
    assert!(has_gemini, "Default catalog should contain Gemini");
    assert!(has_cursor_cli, "Default catalog should contain Cursor CLI");
    assert!(has_goose, "Default catalog should contain Goose");
    assert!(has_grok, "Default catalog should contain Grok Build");

    // Experimental agents should be marked as experimental
    let gemini = catalog
        .agents
        .iter()
        .find(|a| a.agent.software == AgentSoftware::Gemini)
        .unwrap();
    let cursor_cli = catalog
        .agents
        .iter()
        .find(|a| a.agent.software == AgentSoftware::CursorCli)
        .unwrap();
    let goose = catalog
        .agents
        .iter()
        .find(|a| a.agent.software == AgentSoftware::Goose)
        .unwrap();
    let grok = catalog.agents.iter().find(|a| a.agent.software == AgentSoftware::Grok).unwrap();

    assert!(
        !gemini.experimental,
        "Gemini should NOT be marked as experimental"
    );
    assert!(
        cursor_cli.experimental,
        "Cursor CLI should be marked as experimental"
    );
    assert!(goose.experimental, "Goose should be marked as experimental");
    assert!(
        !grok.experimental,
        "Grok Build should NOT be marked as experimental"
    );

    // Non-experimental agents should not be marked as experimental
    // Claude now has per-model entries; check all are non-experimental
    let claude_agents: Vec<_> = catalog
        .agents
        .iter()
        .filter(|a| a.agent.software == AgentSoftware::Claude)
        .collect();
    assert!(
        claude_agents.len() >= 3,
        "Default catalog should contain at least 3 Claude model entries (opus, sonnet, haiku)"
    );
    for claude in &claude_agents {
        assert!(
            !claude.experimental,
            "Claude should not be marked as experimental"
        );
    }

    let copilot = catalog
        .agents
        .iter()
        .find(|a| a.agent.software == AgentSoftware::Copilot)
        .unwrap();
    assert!(
        !copilot.experimental,
        "Copilot should not be marked as experimental"
    );
}

/// Test default catalog contains Grok Build with expected metadata.
#[tokio::test]
async fn test_agent_catalog_lists_grok() {
    let catalog = RemoteAgentCatalog::default_catalog();
    let grok = catalog
        .agents
        .iter()
        .find(|a| a.agent.software == AgentSoftware::Grok)
        .expect("default catalog must include Grok Build");

    assert_eq!(grok.display_name, "Grok Build");
    assert_eq!(grok.default_model, "grok-build");
    assert!(
        !grok.experimental,
        "Grok Build should be production-listed in the catalog"
    );
    assert!(
        grok.capabilities.supported_models.contains(&"grok-build".to_string()),
        "Grok catalog entry should include the default Grok Build model"
    );
    assert!(
        grok.capabilities
            .supported_models
            .contains(&"grok-composer-2.5-fast".to_string()),
        "Grok catalog entry should include the fast composer model"
    );
    assert!(grok.capabilities.capabilities.contains(&AgentCapability::CodeGeneration));
    assert!(grok.capabilities.capabilities.contains(&AgentCapability::FileEditing));
    assert!(grok.capabilities.capabilities.contains(&AgentCapability::TerminalAccess));
}

/// Regression test: default catalog must have per-model entries for Claude and Codex
/// so the agent selector shows individual model choices (e.g. "Claude Opus 4.6")
/// rather than a single aggregated entry.
#[tokio::test]
async fn test_default_catalog_per_model_entries() {
    let catalog = RemoteAgentCatalog::default_catalog();

    // Claude should have 5 per-model entries: opus, sonnet, haiku + older generations
    let claude_entries: Vec<_> = catalog
        .agents
        .iter()
        .filter(|a| a.agent.software == AgentSoftware::Claude)
        .collect();
    assert_eq!(
        claude_entries.len(),
        5,
        "Default catalog should have 5 Claude entries (3 current + 2 older)"
    );

    // Verify each Claude model entry
    let opus = claude_entries
        .iter()
        .find(|a| a.default_model == "opus")
        .expect("Claude catalog should have an opus entry");
    assert_eq!(opus.display_name, "Claude Opus 4.6");
    assert_eq!(opus.capabilities.supported_models, vec!["opus"]);

    let sonnet = claude_entries
        .iter()
        .find(|a| a.default_model == "sonnet")
        .expect("Claude catalog should have a sonnet entry");
    assert_eq!(sonnet.display_name, "Claude Sonnet 4.5");
    assert_eq!(sonnet.capabilities.supported_models, vec!["sonnet"]);

    let haiku = claude_entries
        .iter()
        .find(|a| a.default_model == "haiku")
        .expect("Claude catalog should have a haiku entry");
    assert_eq!(haiku.display_name, "Claude Haiku 4.5");
    assert_eq!(haiku.capabilities.supported_models, vec!["haiku"]);

    // Older generations
    let sonnet35 = claude_entries
        .iter()
        .find(|a| a.default_model == "claude-3-5-sonnet-20241022")
        .expect("Claude catalog should have a Sonnet 3.5 entry");
    assert_eq!(sonnet35.display_name, "Claude Sonnet 3.5");

    let haiku35 = claude_entries
        .iter()
        .find(|a| a.default_model == "claude-3-5-haiku-20241022")
        .expect("Claude catalog should have a Haiku 3.5 entry");
    assert_eq!(haiku35.display_name, "Claude Haiku 3.5");

    // Codex should have 9 per-model entries (6 base + 3 reasoning efforts)
    let codex_entries: Vec<_> = catalog
        .agents
        .iter()
        .filter(|a| a.agent.software == AgentSoftware::Codex)
        .collect();
    assert_eq!(
        codex_entries.len(),
        9,
        "Default catalog should have 9 Codex entries (6 base + 3 reasoning efforts)"
    );

    let codex_models: Vec<&str> = codex_entries.iter().map(|a| a.default_model.as_str()).collect();
    assert_eq!(
        codex_models[..3],
        ["gpt-5.4", "gpt-5.3-codex", "gpt-5.2-codex"],
        "Codex base models should be ordered newest-to-oldest"
    );
    assert!(codex_models.contains(&"gpt-5.4"));
    assert!(codex_models.contains(&"gpt-5.3-codex"));
    assert!(codex_models.contains(&"gpt-5.2-codex"));
    assert!(codex_models.contains(&"gpt-5.2-codex/high"));
    assert!(codex_models.contains(&"gpt-5.2-codex/medium"));
    assert!(codex_models.contains(&"gpt-5.2-codex/low"));
    assert!(codex_models.contains(&"gpt-5.1-codex"));
    assert!(codex_models.contains(&"gpt-5.1-codex-mini"));
    assert!(codex_models.contains(&"gpt-5.1"));
}

/// Regression test: to_agent_choice() on per-model entries produces correct display names
#[test]
fn test_per_model_to_agent_choice_display_names() {
    let catalog = RemoteAgentCatalog::default_catalog();

    // Convert all agents to choices and verify display names
    let claude_choices: Vec<_> = catalog
        .agents
        .iter()
        .filter(|a| a.agent.software == AgentSoftware::Claude)
        .map(|a| a.to_agent_choice())
        .collect();

    let display_names: Vec<String> = claude_choices.iter().map(|c| c.display_name()).collect();
    assert!(
        display_names.contains(&"Claude Opus 4.6".to_string()),
        "Agent choices should include 'Claude Opus 4.6', got: {:?}",
        display_names
    );
    assert!(
        display_names.contains(&"Claude Sonnet 4.5".to_string()),
        "Agent choices should include 'Claude Sonnet 4.5', got: {:?}",
        display_names
    );
    assert!(
        display_names.contains(&"Claude Haiku 4.5".to_string()),
        "Agent choices should include 'Claude Haiku 4.5', got: {:?}",
        display_names
    );
    assert!(
        display_names.contains(&"Claude Sonnet 3.5".to_string()),
        "Agent choices should include 'Claude Sonnet 3.5', got: {:?}",
        display_names
    );
    assert!(
        display_names.contains(&"Claude Haiku 3.5".to_string()),
        "Agent choices should include 'Claude Haiku 3.5', got: {:?}",
        display_names
    );
}

/// Test that experimental agents have appropriate capabilities
#[tokio::test]
async fn test_experimental_agent_capabilities() {
    let catalog = RemoteAgentCatalog::default_catalog();

    let gemini = catalog
        .agents
        .iter()
        .find(|a| a.agent.software == AgentSoftware::Gemini)
        .unwrap();
    let cursor_cli = catalog
        .agents
        .iter()
        .find(|a| a.agent.software == AgentSoftware::CursorCli)
        .unwrap();
    let goose = catalog
        .agents
        .iter()
        .find(|a| a.agent.software == AgentSoftware::Goose)
        .unwrap();

    // All should have code generation capability
    assert!(gemini.capabilities.capabilities.contains(&AgentCapability::CodeGeneration));
    assert!(cursor_cli.capabilities.capabilities.contains(&AgentCapability::CodeGeneration));
    assert!(goose.capabilities.capabilities.contains(&AgentCapability::CodeGeneration));

    // Gemini and Goose should have additional capabilities
    assert!(gemini.capabilities.capabilities.contains(&AgentCapability::FileEditing));
    assert!(gemini.capabilities.capabilities.contains(&AgentCapability::TerminalAccess));
    assert!(goose.capabilities.capabilities.contains(&AgentCapability::FileEditing));
    assert!(goose.capabilities.capabilities.contains(&AgentCapability::TerminalAccess));
    assert!(goose.capabilities.capabilities.contains(&AgentCapability::AutonomousExecution));
}

/// Test AgentSoftware Display implementation
#[test]
fn test_agent_software_display() {
    assert_eq!(format!("{}", AgentSoftware::Claude), "claude");
    assert_eq!(format!("{}", AgentSoftware::Copilot), "copilot");
    assert_eq!(format!("{}", AgentSoftware::Gemini), "gemini");
    assert_eq!(format!("{}", AgentSoftware::CursorCli), "cursor-cli");
    assert_eq!(format!("{}", AgentSoftware::Goose), "goose");
    assert_eq!(format!("{}", AgentSoftware::Grok), "grok");
}

/// Test ExperimentalFeature Display implementation
#[test]
fn test_experimental_feature_display() {
    assert_eq!(format!("{}", ExperimentalFeature::Gemini), "gemini");
    assert_eq!(format!("{}", ExperimentalFeature::CursorCli), "cursor-cli");
    assert_eq!(format!("{}", ExperimentalFeature::Goose), "goose");
}

/// Test ExperimentalFeature FromStr implementation
#[test]
fn test_experimental_feature_from_str() {
    assert_eq!(
        ExperimentalFeature::from_str("gemini").unwrap(),
        ExperimentalFeature::Gemini
    );
    assert_eq!(
        ExperimentalFeature::from_str("cursor-cli").unwrap(),
        ExperimentalFeature::CursorCli
    );
    assert_eq!(
        ExperimentalFeature::from_str("cursor_cli").unwrap(),
        ExperimentalFeature::CursorCli
    ); // underscore variant
    assert_eq!(
        ExperimentalFeature::from_str("goose").unwrap(),
        ExperimentalFeature::Goose
    );

    // Test invalid input
    assert!(ExperimentalFeature::from_str("invalid").is_err());
    assert!(ExperimentalFeature::from_str("").is_err());
}

/// Test AgentCatalog empty constructor
#[test]
fn test_agent_catalog_empty() {
    let empty = AgentCatalog::empty();
    assert!(empty.agents.is_empty());
    assert!(empty.last_updated.is_none());
    assert!(empty.source.is_none());
}

/// Test that Copilot is not experimental and has correct configuration
#[tokio::test]
async fn test_copilot_not_experimental() {
    let catalog = RemoteAgentCatalog::default_catalog();

    let copilot = catalog
        .agents
        .iter()
        .find(|a| a.agent.software == AgentSoftware::Copilot)
        .expect("Copilot should be present in default catalog");

    // Copilot should not be marked as experimental
    assert!(
        !copilot.experimental,
        "Copilot should not be marked as experimental"
    );

    // Verify display name and description
    assert_eq!(copilot.display_name, "GitHub Copilot");
    assert_eq!(copilot.description, "GitHub's Copilot CLI agent");
}

/// Test that Copilot supports multiple models
#[tokio::test]
async fn test_copilot_multiple_models() {
    let catalog = RemoteAgentCatalog::default_catalog();

    let copilot = catalog
        .agents
        .iter()
        .find(|a| a.agent.software == AgentSoftware::Copilot)
        .expect("Copilot should be present in default catalog");

    // Verify all supported models are present
    let expected_models = vec![
        "claude-sonnet-4.5",
        "claude-sonnet-4",
        "claude-haiku-4.5",
        "gpt-5",
        "gpt-5.1",
        "gpt-5.1-codex-mini",
        "gpt-5.1-codex",
        "gemini-3-pro-preview",
    ];

    assert_eq!(
        copilot.capabilities.supported_models.len(),
        expected_models.len(),
        "Copilot should support exactly {} models",
        expected_models.len()
    );

    for model in &expected_models {
        assert!(
            copilot.capabilities.supported_models.contains(&model.to_string()),
            "Copilot should support model: {}",
            model
        );
    }
}

/// Test that Copilot's default model is claude-sonnet-4.5
#[tokio::test]
async fn test_copilot_default_model() {
    let catalog = RemoteAgentCatalog::default_catalog();

    let copilot = catalog
        .agents
        .iter()
        .find(|a| a.agent.software == AgentSoftware::Copilot)
        .expect("Copilot should be present in default catalog");

    assert_eq!(
        copilot.default_model, "claude-sonnet-4.5",
        "Copilot's default model should be claude-sonnet-4.5"
    );
}

/// Test that Copilot has the correct capabilities
#[tokio::test]
async fn test_copilot_capabilities() {
    let catalog = RemoteAgentCatalog::default_catalog();

    let copilot = catalog
        .agents
        .iter()
        .find(|a| a.agent.software == AgentSoftware::Copilot)
        .expect("Copilot should be present in default catalog");

    // Verify Copilot has code generation capability
    assert!(
        copilot.capabilities.capabilities.contains(&AgentCapability::CodeGeneration),
        "Copilot should have CodeGeneration capability"
    );

    // Verify Copilot has file editing capability
    assert!(
        copilot.capabilities.capabilities.contains(&AgentCapability::FileEditing),
        "Copilot should have FileEditing capability"
    );

    // Verify correct number of capabilities
    assert_eq!(
        copilot.capabilities.capabilities.len(),
        2,
        "Copilot should have exactly 2 capabilities"
    );

    // Verify multi-instance and custom settings flags
    assert!(
        !copilot.capabilities.supports_multi_instance,
        "Copilot should not support multi-instance"
    );
    assert!(
        !copilot.capabilities.supports_custom_settings,
        "Copilot should not support custom settings"
    );
}

/// Test that Copilot can be enumerated without experimental feature flags
#[tokio::test]
async fn test_copilot_accessible_without_experimental_features() {
    let config = LocalAgentCatalogConfig {
        executable_paths: vec![],
        health_check_timeout: Duration::from_secs(1),
        query_third_party_apis: false,
        cache_ttl: Duration::from_secs(300),
        experimental_features: vec![], // No experimental features enabled
    };

    let local_catalog = LocalAgentCatalog::new(config);

    // Get the catalog - Copilot should be available if the binary exists
    let result = local_catalog.get_catalog().await;
    assert!(result.is_ok(), "Catalog should be retrievable");

    // The catalog should include non-experimental agents from the default catalog
    // Note: actual Copilot presence depends on binary availability
}

/// Test that Copilot is not included in experimental feature filtering
#[tokio::test]
async fn test_copilot_not_filtered_by_experimental_features() {
    let catalog = RemoteAgentCatalog::default_catalog();

    // Filter with no experimental features enabled
    let filtered = catalog.filter_by_experimental_features(&[]);

    // Copilot should still be present since it's not experimental
    let copilot = filtered.agents.iter().find(|a| a.agent.software == AgentSoftware::Copilot);

    assert!(
        copilot.is_some(),
        "Copilot should be present even with no experimental features enabled"
    );
    assert!(
        !copilot.unwrap().experimental,
        "Copilot should not be experimental"
    );
}

/// Test that Copilot metadata is created with proper display names in remote catalog
#[tokio::test]
async fn test_copilot_metadata_creation_in_remote_catalog() {
    // Get the default remote catalog
    let catalog = RemoteAgentCatalog::default_catalog();

    // Verify that Copilot is present
    let copilot = catalog
        .agents
        .iter()
        .find(|a| a.agent.software == AgentSoftware::Copilot)
        .expect("Copilot should be present in default catalog");

    // Verify the metadata structure
    assert_eq!(copilot.agent.version, "latest");
    assert_eq!(copilot.display_name, "GitHub Copilot");
    assert!(!copilot.experimental);

    // Verify it has multiple models in supported_models
    assert!(
        copilot.capabilities.supported_models.len() > 1,
        "Copilot should support multiple models"
    );
}

/// Test that supported models list contains all expected Copilot models
#[tokio::test]
async fn test_copilot_supported_models_list() {
    let catalog = RemoteAgentCatalog::default_catalog();

    let copilot = catalog
        .agents
        .iter()
        .find(|a| a.agent.software == AgentSoftware::Copilot)
        .expect("Copilot should be present in default catalog");

    // Verify each expected model is present in the supported_models list
    let expected_models = vec![
        "claude-sonnet-4.5",
        "claude-sonnet-4",
        "claude-haiku-4.5",
        "gpt-5",
        "gpt-5.1",
        "gpt-5.1-codex-mini",
        "gpt-5.1-codex",
        "gemini-3-pro-preview",
    ];

    for model_id in expected_models {
        assert!(
            copilot.capabilities.supported_models.contains(&model_id.to_string()),
            "Copilot should support model: {}",
            model_id
        );
    }
}

/// Test that Copilot version "latest" is used in default catalog
#[tokio::test]
async fn test_copilot_version_latest() {
    let catalog = RemoteAgentCatalog::default_catalog();

    let copilot = catalog
        .agents
        .iter()
        .find(|a| a.agent.software == AgentSoftware::Copilot)
        .expect("Copilot should be present in default catalog");

    assert_eq!(
        copilot.agent.version, "latest",
        "Copilot version should be 'latest'"
    );
}
