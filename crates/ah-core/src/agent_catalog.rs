// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent catalog and enumeration functionality
//!
//! This module provides the core functionality for discovering, caching, and
//! enumerating available agents from various sources including local config,
//! remote REST APIs, and built-in defaults.
//!
//! ## Architecture Overview
//!
//! The agent enumeration system supports multiple data sources:
//!
//! 1. **LocalAgentCatalog**: Discovers agents by querying locally installed agent software
//!    - Lists the agents whose executables are installed, each with its own default model
//!    - Starts no program: neither an agent nor its `--version`
//!
//! 2. **RemoteAgentCatalog**: Fetches agent metadata from REST API endpoints
//!    - Retrieves agent capabilities and configurations from remote servers
//!    - Supports caching with configurable TTL and retry behavior
//!    - Handles authentication and error scenarios
//!
//! ## Agent Availability and Health Checking
//!
//! The local catalog looks for each agent's executable and leaves out the agents
//! that have none. It does not run the executable, so an installed agent that
//! cannot start here (a script whose interpreter is missing) is listed and fails
//! when it is launched.
//!
//! ## Model Discovery
//!
//! Model lists for agents can be obtained through multiple mechanisms:
//! - **Local Querying**: An ACP probe (`ah agent models`, an access point), never
//!   of the agents a catalog lists
//! - **Third-party APIs**: Querying servers associated with agent vendors
//! - **Configuration**: Static model lists from configuration files
//! - **REST API**: Dynamic model lists from remote Agent Harbor servers
//!
//! ## Configuration
//!
//! Different catalog implementations accept their own configuration objects:
//! - `LocalAgentCatalogConfig`: Paths, timeouts, health check settings
//! - `RemoteAgentCatalogConfig`: REST URLs, authentication, cache settings, retries
//!
//! ## Local vs Remote Mode Behavior
//!
//! The agent catalog system behaves differently in local vs remote mode:
//!
//! ### Local Mode
//! - Uses `LocalAgentCatalog` to discover actually installed agent software
//! - Creates `AgentBinary` objects for found executables, caching their paths
//! - Applies experimental feature filtering based on client configuration
//! - Only shows agents that are both available locally AND enabled by experimental flags
//! - `AgentBinary` objects guarantee paths have been verified and avoid repeated PATH searches
//!
//! ### Remote Mode
//! - Uses `RemoteAgentCatalog` to fetch agent metadata from REST API
//! - The server provides the complete catalog without client-side filtering
//! - Client experimental flags have no effect - server decides what's available
//! - Falls back to local catalog if remote server is unavailable
//!
//! ### REST Server Behavior
//! - The REST server uses its own `LocalAgentCatalog` instance to generate catalog responses
//! - Server applies its own experimental feature configuration to determine available agents
//! - Clients receive the server's filtered view, not their own experimental preferences
//!
//! ## Experimental Features
//!
//! Experimental agents are gated behind feature flags with different behavior by mode:
//!
//! - **Local Mode**: Client experimental flags control which experimental agents are shown
//!   from the locally discovered set. Non-experimental agents are always available if installed.
//!
//! - **Remote Mode**: Client experimental flags are ignored. The server determines which
//!   experimental agents are available based on its own configuration.
//!
//! - **Configuration Precedence**: CLI flags > user config > repository config > defaults
//!
//! Individual experimental agents are controlled by `ExperimentalFeature` enum values:
//! - `Gemini`: Google Gemini CLI agent
//! - `CursorCli`: Cursor CLI agent
//! - `Goose`: Block's Goose agent

use crate::acp_probing::ModelInfo;
use ah_domain_types::{
    AcpLaunchCommand, AgentCapabilities, AgentCapability, AgentCatalog, AgentMetadata,
    AgentSoftware, AgentSoftwareBuild, ExperimentalFeature,
};
use async_trait::async_trait;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

/// Result type for agent catalog operations
pub type AgentCatalogResult<T> = Result<T, AgentCatalogError>;

/// Errors that can occur during agent catalog operations
#[derive(Debug, thiserror::Error)]
pub enum AgentCatalogError {
    #[error("REST API error: {0}")]
    RestApi(#[from] ah_rest_client::RestClientError),
    #[error("Configuration error: {0}")]
    Config(String),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON parsing error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Cache TTL expired")]
    CacheExpired,
}

/// Cached catalog entry with metadata
#[derive(Debug, Clone)]
struct CachedCatalog {
    catalog: ah_domain_types::AgentCatalog,
    fetched_at: Instant,
}

/// Trait for agent catalog implementations
#[async_trait]
pub trait AgentCatalogProvider {
    /// Get the agent catalog
    async fn get_catalog(&self) -> AgentCatalogResult<ah_domain_types::AgentCatalog>;

    /// Refresh the catalog (force fetch from source)
    async fn refresh(&self) -> AgentCatalogResult<ah_domain_types::AgentCatalog>;

    /// Check if the catalog source is available
    async fn is_available(&self) -> bool;
}

/// Configuration for local agent catalog behavior
#[derive(Debug, Clone)]
pub struct LocalAgentCatalogConfig {
    /// Paths to search for agent executables
    pub executable_paths: Vec<std::path::PathBuf>,
    /// Timeout for health checks
    pub health_check_timeout: Duration,
    /// Whether to query third-party APIs for model lists
    pub query_third_party_apis: bool,
    /// Cache TTL for local catalog data
    pub cache_ttl: Duration,
    /// Enabled experimental features
    pub experimental_features: Vec<ExperimentalFeature>,
}

/// Configuration for remote agent catalog behavior
#[derive(Debug, Clone)]
pub struct RemoteAgentCatalogConfig {
    /// REST server URL for remote agent discovery
    pub rest_server_url: String,
    /// Cache TTL for remote catalog data
    pub cache_ttl: Duration,
    /// Maximum number of retry attempts for REST calls
    pub max_retries: usize,
    /// Base delay between retries (exponential backoff)
    pub retry_delay: Duration,
}

/// Remote agent catalog with caching and REST API integration
#[derive(Debug)]
pub struct RemoteAgentCatalog {
    config: RemoteAgentCatalogConfig,
    _rest_client: ah_rest_client::RestClient,
    cache: RwLock<Option<CachedCatalog>>,
}

#[async_trait]
impl AgentsEnumerator for RemoteAgentCatalog {
    async fn enumerate_agents(&self) -> AgentCatalogResult<ah_domain_types::AgentCatalog> {
        self.get_catalog().await
    }

    async fn refresh(&self) -> AgentCatalogResult<ah_domain_types::AgentCatalog> {
        AgentCatalogProvider::refresh(self).await
    }
}

impl RemoteAgentCatalog {
    fn sort_agent_metadata(mut agents: Vec<AgentMetadata>) -> Vec<AgentMetadata> {
        let mut indexed_agents: Vec<(usize, AgentMetadata)> =
            agents.drain(..).enumerate().collect();
        indexed_agents.sort_by(|(left_idx, left), (right_idx, right)| {
            let provider_cmp = left
                .agent
                .software
                .display_name()
                .to_ascii_lowercase()
                .cmp(&right.agent.software.display_name().to_ascii_lowercase());
            if provider_cmp != std::cmp::Ordering::Equal {
                return provider_cmp;
            }

            if let (Some(left_key), Some(right_key)) = (
                Self::numeric_model_sort_key(&left.default_model),
                Self::numeric_model_sort_key(&right.default_model),
            ) {
                let version_cmp = Self::compare_numeric_model_keys_desc(&left_key, &right_key);
                if version_cmp != std::cmp::Ordering::Equal {
                    return version_cmp;
                }
            }

            left_idx.cmp(right_idx)
        });

        indexed_agents.into_iter().map(|(_, agent)| agent).collect()
    }

    fn numeric_model_sort_key(model: &str) -> Option<Vec<u32>> {
        let base = model.split('/').next().unwrap_or(model);
        let mut numbers = Vec::new();
        let mut current = String::new();

        for ch in base.chars() {
            if ch.is_ascii_digit() {
                current.push(ch);
            } else if !current.is_empty() {
                if let Ok(value) = current.parse::<u32>() {
                    numbers.push(value);
                }
                current.clear();
            }
        }

        if !current.is_empty() {
            if let Ok(value) = current.parse::<u32>() {
                numbers.push(value);
            }
        }

        if numbers.is_empty() {
            None
        } else {
            Some(numbers)
        }
    }

    fn compare_numeric_model_keys_desc(left: &[u32], right: &[u32]) -> std::cmp::Ordering {
        for (left_part, right_part) in left.iter().zip(right.iter()) {
            let cmp = right_part.cmp(left_part);
            if cmp != std::cmp::Ordering::Equal {
                return cmp;
            }
        }

        right.len().cmp(&left.len())
    }

    /// Create a new remote agent catalog
    pub fn new(config: RemoteAgentCatalogConfig) -> Self {
        let url = url::Url::parse(&config.rest_server_url).expect("Invalid REST server URL");
        let rest_client = ah_rest_client::RestClient::new(
            url,
            ah_rest_client::AuthConfig {
                method: ah_rest_client::AuthMethod::None,
                org_id: None,
                team_id: None,
                user_id: None,
            },
        );

        Self {
            config,
            _rest_client: rest_client,
            cache: RwLock::new(None),
        }
    }

    /// Check if the remote server is available
    pub async fn is_available(&self) -> bool {
        // Simple connectivity check - try to reach the server
        // For now, return false to force local catalog usage
        // TODO: Implement actual connectivity check
        false
    }

    /// Refresh the catalog (force fetch from source)
    pub async fn refresh(&self) -> AgentCatalogResult<ah_domain_types::AgentCatalog> {
        self.fetch_from_rest().await
    }

    /// Fetch catalog from all available sources and merge them
    async fn fetch_catalog(&self) -> AgentCatalogResult<ah_domain_types::AgentCatalog> {
        let mut catalogs = Vec::new();

        // Add local default catalog
        catalogs.push(Self::default_catalog());

        // Add remote catalog if configured
        if let Some(catalog) = self.fetch_remote_catalog().await? {
            catalogs.push(catalog);
        }

        // Merge all catalogs
        let mut merged = ah_domain_types::AgentCatalog::empty();
        for catalog in catalogs {
            merged = merged.merge(catalog);
        }

        // In remote mode, the server provides the catalog as-is.
        // Client experimental flags do not filter the server's catalog.
        merged.agents = Self::sort_agent_metadata(merged.agents);

        Ok(merged)
    }

    /// Fetch catalog from remote REST API with retry logic
    async fn fetch_from_rest(&self) -> AgentCatalogResult<ah_domain_types::AgentCatalog> {
        let mut last_error = None;

        for attempt in 0..self.config.max_retries {
            match self.fetch_remote_catalog().await {
                Ok(Some(catalog)) => return Ok(catalog),
                Ok(None) => return Ok(ah_domain_types::AgentCatalog::empty()),
                Err(e) => {
                    last_error = Some(e);
                    if attempt < self.config.max_retries - 1 {
                        tokio::time::sleep(self.config.retry_delay * (attempt as u32 + 1)).await;
                    }
                }
            }
        }

        Err(last_error.unwrap())
    }

    /// Fetch catalog from remote REST API
    async fn fetch_remote_catalog(
        &self,
    ) -> AgentCatalogResult<Option<ah_domain_types::AgentCatalog>> {
        // This is a placeholder - in practice, this would call the REST API
        // For now, return None to indicate no remote catalog available
        Ok(None)
    }

    /// Convert REST API capabilities to catalog
    #[allow(dead_code)]
    fn capabilities_to_catalog(
        &self,
        _capabilities: Vec<ah_rest_api_contract::AgentCapability>,
    ) -> ah_domain_types::AgentCatalog {
        // Placeholder implementation - in practice, this would convert REST API capabilities
        // to domain types. For now, return empty catalog.
        ah_domain_types::AgentCatalog::empty()
    }

    /// Convert REST API capability to agent metadata
    #[allow(dead_code)]
    fn capability_to_metadata(
        capability: ah_rest_api_contract::AgentCapability,
    ) -> Option<ah_domain_types::AgentMetadata> {
        // Map agent_type to AgentSoftware
        let software = match capability.agent_type.as_str() {
            "claude-code" => AgentSoftware::Claude,
            "copilot" => AgentSoftware::Copilot,
            "gemini" => AgentSoftware::Gemini,
            "cursor-cli" => AgentSoftware::CursorCli,
            "goose" => AgentSoftware::Goose,
            "grok" => AgentSoftware::Grok,
            "minimax-code" => AgentSoftware::MinimaxCode,
            "agy" | "antigravity" => AgentSoftware::AntiGravity,
            _ => return None,
        };

        let version = capability.versions.first().cloned().unwrap_or_else(|| "latest".to_string());

        Some(ah_domain_types::AgentMetadata {
            agent: ah_domain_types::AgentSoftwareBuild { software, version },
            display_name: capability.agent_type.clone(),
            description: format!("{} agent", capability.agent_type),
            experimental: false,
            capabilities: ah_domain_types::AgentCapabilities {
                supported_models: vec!["default".to_string()],
                supports_multi_instance: false,
                supports_custom_settings: false,
                capabilities: vec![
                    ah_domain_types::AgentCapability::CodeGeneration,
                    ah_domain_types::AgentCapability::FileEditing,
                ],
            },
            default_model: "default".to_string(),
            acp_stdio_launch_command: None,
        })
    }

    /// Create default catalog with built-in agents
    ///
    /// This provides the initial "baked-in" defaults used before dynamic discovery.
    /// Agents that support ACP (like Claude and Codex) have their `acp_stdio_launch_command`
    /// set if the corresponding ACP wrapper binary is available in PATH.
    ///
    /// Note: Claude and Codex are NOT separate "ACP agents" - they are single agents
    /// that happen to support the ACP protocol when the wrapper binaries are installed.
    /// The `acp_stdio_launch_command` field indicates ACP capability;
    /// a catalog refresh starts no agent to ask for its models.
    pub fn default_catalog() -> ah_domain_types::AgentCatalog {
        // Check for ACP wrapper binaries to set acp_stdio_launch_command on main agents
        let claude_acp_cmd = if which::which("claude-code-acp").is_ok() {
            Some(AcpLaunchCommand {
                binary: "claude-code-acp".into(),
                args: vec![],
            })
        } else {
            None
        };

        let codex_acp_cmd = if which::which("codex-acp").is_ok() {
            Some(AcpLaunchCommand {
                binary: "codex-acp".into(),
                args: vec![],
            })
        } else {
            None
        };

        let claude_capabilities = vec![
            ah_domain_types::AgentCapability::CodeGeneration,
            ah_domain_types::AgentCapability::FileEditing,
            ah_domain_types::AgentCapability::TerminalAccess,
        ];
        let codex_capabilities = claude_capabilities.clone();

        // Create per-model entries so each model appears as a distinct choice in the
        // agent selector.
        let agents = Self::sort_agent_metadata(vec![
            // Claude Fable
            ah_domain_types::AgentMetadata {
                agent: ah_domain_types::AgentSoftwareBuild {
                    software: AgentSoftware::Claude,
                    version: "latest".to_string(),
                },
                display_name: "Claude Fable".to_string(),
                description: "Anthropic's Claude Code agent for software development".to_string(),
                experimental: false,
                capabilities: ah_domain_types::AgentCapabilities {
                    supported_models: vec![
                        ah_domain_types::model_defaults::agent_model(AgentSoftware::Claude)
                            .unwrap_or_else(|| "default".to_string()),
                    ],
                    supports_multi_instance: true,
                    supports_custom_settings: true,
                    capabilities: claude_capabilities.clone(),
                },
                default_model: "default".to_string(),
                acp_stdio_launch_command: claude_acp_cmd.clone(),
            },
            // Codex (latest)
            ah_domain_types::AgentMetadata {
                agent: ah_domain_types::AgentSoftwareBuild {
                    software: AgentSoftware::Codex,
                    version: "latest".to_string(),
                },
                display_name: "Codex".to_string(),
                description: "OpenAI's Codex CLI agent for code assistance".to_string(),
                experimental: false,
                capabilities: ah_domain_types::AgentCapabilities {
                    supported_models: vec![
                        ah_domain_types::model_defaults::agent_model(AgentSoftware::Codex)
                            .unwrap_or_else(|| "default".to_string()),
                    ],
                    supports_multi_instance: true,
                    supports_custom_settings: true,
                    capabilities: codex_capabilities.clone(),
                },
                default_model: "default".to_string(),
                acp_stdio_launch_command: codex_acp_cmd.clone(),
            },
            // GitHub Copilot CLI
            ah_domain_types::AgentMetadata {
                agent: ah_domain_types::AgentSoftwareBuild {
                    software: AgentSoftware::Copilot,
                    version: "latest".to_string(),
                },
                display_name: "GitHub Copilot".to_string(),
                description: "GitHub's Copilot CLI agent".to_string(),
                experimental: false,
                capabilities: ah_domain_types::AgentCapabilities {
                    supported_models: vec![
                        ah_domain_types::model_defaults::agent_model(AgentSoftware::Copilot)
                            .unwrap_or_else(|| "default".to_string()),
                    ],
                    supports_multi_instance: false,
                    supports_custom_settings: false,
                    capabilities: vec![
                        ah_domain_types::AgentCapability::CodeGeneration,
                        ah_domain_types::AgentCapability::FileEditing,
                    ],
                },
                default_model: "default".to_string(),
                acp_stdio_launch_command: None,
            },
            // Google Gemini (experimental)
            ah_domain_types::AgentMetadata {
                agent: ah_domain_types::AgentSoftwareBuild {
                    software: AgentSoftware::Gemini,
                    version: "latest".to_string(),
                },
                display_name: "Google Gemini".to_string(),
                description: "Google's Gemini CLI agent for code assistance".to_string(),
                experimental: false,
                capabilities: ah_domain_types::AgentCapabilities {
                    supported_models: vec![
                        ah_domain_types::model_defaults::agent_model(AgentSoftware::Gemini)
                            .unwrap_or_else(|| "default".to_string()),
                    ],
                    supports_multi_instance: true,
                    supports_custom_settings: true,
                    capabilities: vec![
                        ah_domain_types::AgentCapability::CodeGeneration,
                        ah_domain_types::AgentCapability::FileEditing,
                        ah_domain_types::AgentCapability::TerminalAccess,
                    ],
                },
                default_model: "default".to_string(),
                acp_stdio_launch_command: None,
            },
            // OpenCode - native ACP agent (launches as `opencode-local acp`)
            ah_domain_types::AgentMetadata {
                agent: ah_domain_types::AgentSoftwareBuild {
                    software: AgentSoftware::Opencode,
                    version: "latest".to_string(),
                },
                display_name: "OpenCode".to_string(),
                description:
                    "OpenCode agent with native ACP support (launches as `opencode-local acp`)."
                        .to_string(),
                experimental: false,
                capabilities: ah_domain_types::AgentCapabilities {
                    supported_models: vec![
                        ah_domain_types::model_defaults::agent_model(AgentSoftware::Opencode)
                            .unwrap_or_else(|| "default".to_string()),
                    ],
                    supports_multi_instance: false,
                    supports_custom_settings: true,
                    capabilities: vec![
                        ah_domain_types::AgentCapability::CodeGeneration,
                        ah_domain_types::AgentCapability::FileEditing,
                        ah_domain_types::AgentCapability::TerminalAccess,
                    ],
                },
                default_model: "default".to_string(),
                acp_stdio_launch_command: Some(AcpLaunchCommand {
                    binary: "opencode-local".into(),
                    args: vec!["acp".to_string()],
                }),
            },
            // Cursor CLI (experimental)
            ah_domain_types::AgentMetadata {
                agent: ah_domain_types::AgentSoftwareBuild {
                    software: AgentSoftware::CursorCli,
                    version: "latest".to_string(),
                },
                display_name: "Cursor CLI".to_string(),
                description: "Cursor's command-line agent for AI-assisted development".to_string(),
                experimental: true,
                capabilities: ah_domain_types::AgentCapabilities {
                    supported_models: vec![
                        ah_domain_types::model_defaults::agent_model(AgentSoftware::CursorCli)
                            .unwrap_or_else(|| "default".to_string()),
                    ],
                    supports_multi_instance: false,
                    supports_custom_settings: false,
                    capabilities: vec![
                        ah_domain_types::AgentCapability::CodeGeneration,
                        ah_domain_types::AgentCapability::FileEditing,
                    ],
                },
                default_model: "default".to_string(),
                acp_stdio_launch_command: None,
            },
            // Goose - native ACP agent (launches as `goose acp`)
            ah_domain_types::AgentMetadata {
                agent: ah_domain_types::AgentSoftwareBuild {
                    software: AgentSoftware::Goose,
                    version: "latest".to_string(),
                },
                display_name: "Goose".to_string(),
                description:
                    "Block's Goose agent with native ACP support (launches as `goose acp`)."
                        .to_string(),
                experimental: true,
                capabilities: ah_domain_types::AgentCapabilities {
                    supported_models: vec![
                        ah_domain_types::model_defaults::agent_model(AgentSoftware::Goose)
                            .unwrap_or_else(|| "default".to_string()),
                    ],
                    supports_multi_instance: false,
                    supports_custom_settings: true,
                    capabilities: vec![
                        ah_domain_types::AgentCapability::CodeGeneration,
                        ah_domain_types::AgentCapability::FileEditing,
                        ah_domain_types::AgentCapability::TerminalAccess,
                        ah_domain_types::AgentCapability::AutonomousExecution,
                    ],
                },
                default_model: "default".to_string(),
                acp_stdio_launch_command: Some(AcpLaunchCommand {
                    binary: "goose".into(),
                    args: vec!["acp".to_string()],
                }),
            },
            // xAI Grok Build CLI
            ah_domain_types::AgentMetadata {
                agent: ah_domain_types::AgentSoftwareBuild {
                    software: AgentSoftware::Grok,
                    version: "latest".to_string(),
                },
                display_name: "Grok Build".to_string(),
                description: "xAI's Grok Build CLI agent with headless, native TUI, and ACP modes."
                    .to_string(),
                experimental: false,
                capabilities: ah_domain_types::AgentCapabilities {
                    // `ah agent models --agent grok` lists the Grok Build CLI's own
                    // model IDs, which are not the xAI provider API default
                    // (`model_defaults::XAI`) the launcher passes to `grok -m`.
                    // specs/CLI/server.md names both of these, grok-build first.
                    supported_models: vec![
                        ah_domain_types::model_defaults::identifiers::GROK_BUILD.to_string(),
                        ah_domain_types::model_defaults::identifiers::GROK_COMPOSER_2_5_FAST
                            .to_string(),
                    ],
                    supports_multi_instance: true,
                    supports_custom_settings: true,
                    capabilities: vec![
                        ah_domain_types::AgentCapability::CodeGeneration,
                        ah_domain_types::AgentCapability::FileEditing,
                        ah_domain_types::AgentCapability::TerminalAccess,
                        ah_domain_types::AgentCapability::AutonomousExecution,
                    ],
                },
                default_model: ah_domain_types::model_defaults::identifiers::GROK_BUILD.to_string(),
                acp_stdio_launch_command: None,
            },
            // MiniMax Code (`mcode`): native TUI, headless `mcode exec`, and ACP
            // (`mcode acp`), which `ah agent models` probes for the live model
            // list before falling back to these.
            ah_domain_types::AgentMetadata {
                agent: ah_domain_types::AgentSoftwareBuild {
                    software: AgentSoftware::MinimaxCode,
                    version: "latest".to_string(),
                },
                display_name: "MiniMax Code".to_string(),
                description: "MiniMax's MiniMax Code CLI agent with headless, native TUI, and \
                              ACP modes."
                    .to_string(),
                experimental: false,
                capabilities: ah_domain_types::AgentCapabilities {
                    supported_models: vec![
                        ah_domain_types::model_defaults::identifiers::MINIMAX_M3.to_string(),
                        ah_domain_types::model_defaults::identifiers::MINIMAX_M3_1_FLASH
                            .to_string(),
                    ],
                    supports_multi_instance: true,
                    supports_custom_settings: true,
                    capabilities: vec![
                        ah_domain_types::AgentCapability::CodeGeneration,
                        ah_domain_types::AgentCapability::FileEditing,
                        ah_domain_types::AgentCapability::TerminalAccess,
                        ah_domain_types::AgentCapability::AutonomousExecution,
                    ],
                },
                default_model: ah_domain_types::model_defaults::identifiers::MINIMAX_M3.to_string(),
                acp_stdio_launch_command: Some(AcpLaunchCommand {
                    binary: "mcode".into(),
                    args: vec!["acp".to_string()],
                }),
            },
            // Sourcegraph Amp Code
            ah_domain_types::AgentMetadata {
                agent: ah_domain_types::AgentSoftwareBuild {
                    software: AgentSoftware::Amp,
                    version: "latest".to_string(),
                },
                display_name: "Amp Code".to_string(),
                description: "Sourcegraph's Amp Code agent for autonomous AI coding".to_string(),
                experimental: false,
                capabilities: ah_domain_types::AgentCapabilities {
                    supported_models: vec![
                        ah_domain_types::model_defaults::agent_model(AgentSoftware::Amp)
                            .unwrap_or_else(|| "default".to_string()),
                    ],
                    supports_multi_instance: false,
                    supports_custom_settings: true,
                    capabilities: vec![
                        ah_domain_types::AgentCapability::CodeGeneration,
                        ah_domain_types::AgentCapability::FileEditing,
                        ah_domain_types::AgentCapability::TerminalAccess,
                        ah_domain_types::AgentCapability::AutonomousExecution,
                    ],
                },
                default_model: "default".to_string(),
                acp_stdio_launch_command: None,
            },
            // AntiGravity CLI
            ah_domain_types::AgentMetadata {
                agent: ah_domain_types::AgentSoftwareBuild {
                    software: AgentSoftware::AntiGravity,
                    version: "latest".to_string(),
                },
                display_name: "AntiGravity CLI".to_string(),
                description: "AntiGravity CLI agent with headless (--print) and native TUI modes."
                    .to_string(),
                experimental: false,
                capabilities: ah_domain_types::AgentCapabilities {
                    supported_models: vec![
                        ah_domain_types::model_defaults::agent_model(AgentSoftware::AntiGravity)
                            .unwrap_or_else(|| "default".to_string()),
                    ],
                    supports_multi_instance: true,
                    supports_custom_settings: true,
                    capabilities: vec![
                        ah_domain_types::AgentCapability::CodeGeneration,
                        ah_domain_types::AgentCapability::FileEditing,
                        ah_domain_types::AgentCapability::TerminalAccess,
                        ah_domain_types::AgentCapability::AutonomousExecution,
                    ],
                },
                default_model: "default".to_string(),
                // agy exposes no ACP transport.
                acp_stdio_launch_command: None,
            },
        ]);

        ah_domain_types::AgentCatalog {
            agents,
            last_updated: Some(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_secs() as i64,
            ),
            source: Some("built-in".to_string()),
        }
    }
}

#[async_trait]
impl AgentCatalogProvider for RemoteAgentCatalog {
    async fn get_catalog(&self) -> AgentCatalogResult<ah_domain_types::AgentCatalog> {
        // Check cache first
        if let Some(cached) = self.cache.read().await.as_ref() {
            if cached.fetched_at.elapsed() < self.config.cache_ttl {
                return Ok(cached.catalog.clone());
            }
        }

        // Fetch fresh catalog
        let catalog = self.fetch_catalog().await?;

        // Update cache
        let cached = CachedCatalog {
            catalog: catalog.clone(),
            fetched_at: Instant::now(),
        };
        *self.cache.write().await = Some(cached);

        Ok(catalog)
    }

    async fn refresh(&self) -> AgentCatalogResult<ah_domain_types::AgentCatalog> {
        // Clear cache
        *self.cache.write().await = None;

        // Fetch fresh catalog
        self.get_catalog().await
    }

    async fn is_available(&self) -> bool {
        RemoteAgentCatalog::is_available(self).await
    }
}

/// Convert REST API capabilities to domain catalog
fn _capabilities_to_catalog(
    _capabilities: Vec<ah_rest_api_contract::AgentCapability>,
) -> ah_domain_types::AgentCatalog {
    // Placeholder implementation - in practice, this would convert REST API capabilities
    // to domain types. For now, return empty catalog.
    ah_domain_types::AgentCatalog::empty()
}

/// Local agent catalog that discovers agents by checking installed software
///
/// Uses AgentBinary objects to represent discovered agents, ensuring that:
/// - Binary paths are only resolved once per agent
/// - The presence of an AgentBinary guarantees the executable was found in PATH
/// - Version information is cached along with the path
#[derive(Debug, Clone)]
pub struct LocalAgentCatalog {
    config: LocalAgentCatalogConfig,
    cache: Arc<RwLock<Option<CachedCatalog>>>,
    /// Discovered agent binaries (only constructed for agents that are actually available)
    /// Key: AgentSoftware, Value: AgentBinary (guarantees path has been verified)
    discovered_binaries:
        Arc<RwLock<std::collections::HashMap<AgentSoftware, crate::agent_binary::AgentBinary>>>,
    is_refreshing: Arc<AtomicBool>,
}

impl LocalAgentCatalog {
    /// Create a new local agent catalog
    pub fn new(config: LocalAgentCatalogConfig) -> Self {
        // Initialize with default catalog to ensure immediate availability
        // Initialize with default catalog, but mark it as stale to ensure we trigger
        // a background refresh immediately upon first access.
        let default_cat = RemoteAgentCatalog::default_catalog();
        let stale_time = Instant::now()
            .checked_sub(config.cache_ttl + Duration::from_secs(1))
            .unwrap_or_else(Instant::now); // Fallback for very fresh boot

        let cached = CachedCatalog {
            catalog: default_cat,
            fetched_at: stale_time,
        };

        Self {
            config,
            cache: Arc::new(RwLock::new(Some(cached))),
            discovered_binaries: Arc::new(RwLock::new(std::collections::HashMap::new())),
            is_refreshing: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Check if an agent software is available locally and return AgentBinary if found
    async fn check_agent_availability(
        &self,
        software: &AgentSoftware,
    ) -> Option<crate::agent_binary::AgentBinary> {
        // First check if we already have a discovered binary for this software
        {
            let binaries = self.discovered_binaries.read().await;
            if let Some(binary) = binaries.get(software) {
                return Some(binary.clone());
            }
        }

        // Check if experimental features are enabled for experimental agents
        match software {
            AgentSoftware::CursorCli | AgentSoftware::Goose => {
                // For experimental agents, check both availability and feature flag
                if !self.is_experimental_feature_enabled(software) {
                    return None;
                }
            }
            _ => {} // Non-experimental agents don't need feature flag check
        }

        // Look for the executable; nothing is started
        if let Some(binary) = crate::agent_binary::AgentBinary::locate(software) {
            // Store the discovered binary to avoid future path searches
            let mut binaries = self.discovered_binaries.write().await;
            binaries.insert(*software, binary.clone());
            Some(binary)
        } else {
            None
        }
    }

    /// Check if an experimental feature is enabled for the given agent software
    fn is_experimental_feature_enabled(&self, software: &AgentSoftware) -> bool {
        let feature = match software {
            AgentSoftware::CursorCli => ExperimentalFeature::CursorCli,
            AgentSoftware::Goose => ExperimentalFeature::Goose,
            // Non-experimental agents don't have feature flags
            _ => return false,
        };
        self.config.experimental_features.contains(&feature)
    }

    /// Get a discovered agent binary by software type
    pub async fn get_agent_binary(
        &self,
        software: &AgentSoftware,
    ) -> Option<crate::agent_binary::AgentBinary> {
        let binaries = self.discovered_binaries.read().await;
        binaries.get(software).cloned()
    }

    /// Get all discovered agent binaries
    pub async fn get_all_agent_binaries(&self) -> Vec<crate::agent_binary::AgentBinary> {
        let binaries = self.discovered_binaries.read().await;
        binaries.values().cloned().collect()
    }

    /// The models the catalog lists for an installed agent, and its ACP launch
    /// command when it has one.
    ///
    /// Building the catalog starts no agent: each installed agent is listed
    /// with its own default model (`specs/ACP.md` § Model Discovery & Routing).
    async fn discover_models(
        &self,
        software: &AgentSoftware,
    ) -> (Vec<ModelInfo>, Option<AcpLaunchCommand>) {
        // Provider discovery supplies explicit choices; the offline fallback
        // offers only the agent's own default, never a model Agent Harbor picked.
        let model = "default".to_string();
        (
            vec![ModelInfo {
                model_id: model.clone(),
                name: "Default".to_string(),
                description: Some("The agent's own default model".to_string()),
            }],
            self.get_acp_launch_command(software),
        )
    }

    /// Get the ACP launch command for an agent, if available
    ///
    /// This checks if the agent supports ACP protocol (either natively or via wrapper)
    /// and returns the appropriate launch command.
    fn get_acp_launch_command(&self, software: &AgentSoftware) -> Option<AcpLaunchCommand> {
        match software {
            AgentSoftware::Claude => {
                if which::which("claude-code-acp").is_ok() {
                    Some(AcpLaunchCommand {
                        binary: "claude-code-acp".into(),
                        args: vec![],
                    })
                } else {
                    None
                }
            }
            AgentSoftware::Codex => {
                if which::which("codex-acp").is_ok() {
                    Some(AcpLaunchCommand {
                        binary: "codex-acp".into(),
                        args: vec![],
                    })
                } else {
                    None
                }
            }
            AgentSoftware::Opencode => Some(AcpLaunchCommand {
                binary: "opencode".into(),
                args: vec!["acp".to_string()],
            }),
            AgentSoftware::Goose => Some(AcpLaunchCommand {
                binary: "goose".into(),
                args: vec!["acp".to_string()],
            }),
            AgentSoftware::Grok => Some(AcpLaunchCommand {
                binary: "grok".into(),
                args: vec!["agent".to_string(), "stdio".to_string()],
            }),
            AgentSoftware::MinimaxCode => Some(AcpLaunchCommand {
                binary: "mcode".into(),
                args: vec!["acp".to_string()],
            }),
            // agy has no ACP transport.
            AgentSoftware::AntiGravity => None,
            _ => None,
        }
    }

    /// Build catalog from available local agents
    ///
    /// This looks for the executables of the known agents and starts none of
    /// them. Claude and Codex are single agents that may support ACP when their
    /// wrapper binaries (claude-code-acp, codex-acp) are installed.
    async fn build_local_catalog(&self) -> AgentCatalogResult<AgentCatalog> {
        let mut agents = Vec::new();

        // Check all known agent software
        for software in [
            AgentSoftware::Claude,
            AgentSoftware::Codex,
            AgentSoftware::Copilot,
            AgentSoftware::Gemini,
            AgentSoftware::CursorCli,
            AgentSoftware::Opencode,
            AgentSoftware::Goose,
            AgentSoftware::Grok,
            AgentSoftware::MinimaxCode,
            AgentSoftware::Amp,
            AgentSoftware::AntiGravity,
        ]
        .iter()
        {
            if let Some(_agent_binary) = self.check_agent_availability(software).await {
                // AgentBinary is now cached and available; discover_models()
                // lists the agent without starting it.
                let (models, launch_cmd) = self.discover_models(software).await;

                // Create separate AgentMetadata for each model
                for model_info in models {
                    let metadata = self.create_agent_metadata_for_model(
                        *software,
                        model_info,
                        launch_cmd.clone(),
                    );
                    agents.push(metadata);
                }
            }
        }

        // Note: We no longer add separate ACP wrapper entries for Claude and Codex.
        // Instead, Claude and Codex entries have acp_stdio_launch_command set when
        // their ACP wrappers are available; the model list itself comes from a
        // probe the user asks for, never from building this catalog.

        Ok(AgentCatalog {
            agents: RemoteAgentCatalog::sort_agent_metadata(agents),
            last_updated: Some(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_secs() as i64,
            ),
            source: Some("local-discovery".to_string()),
        })
    }

    /// Create agent metadata for a discovered agent and specific model
    fn create_agent_metadata_for_model(
        &self,
        software: AgentSoftware,
        model_info: ModelInfo,
        launch_cmd: Option<AcpLaunchCommand>,
    ) -> AgentMetadata {
        let model = model_info.model_id;
        // This would build proper metadata based on discovered capabilities
        // For now, return basic metadata
        let (base_display_name, description, experimental, capabilities, acp_stdio_launch_command) =
            match software {
                AgentSoftware::Claude => (
                    "Claude".to_string(),
                    "Anthropic's Claude Code agent".to_string(),
                    false,
                    vec![
                        AgentCapability::CodeGeneration,
                        AgentCapability::FileEditing,
                    ],
                    None,
                ),
                AgentSoftware::Codex => (
                    "Codex".to_string(),
                    "OpenAI's Codex CLI agent".to_string(),
                    false,
                    vec![
                        AgentCapability::CodeGeneration,
                        AgentCapability::FileEditing,
                    ],
                    None,
                ),
                AgentSoftware::Copilot => (
                    "Copilot".to_string(),
                    "GitHub Copilot CLI agent".to_string(),
                    false,
                    vec![
                        AgentCapability::CodeGeneration,
                        AgentCapability::FileEditing,
                    ],
                    None,
                ),
                AgentSoftware::Gemini => (
                    "Google Gemini".to_string(),
                    "Google's Gemini CLI agent".to_string(),
                    false,
                    vec![
                        AgentCapability::CodeGeneration,
                        AgentCapability::FileEditing,
                        AgentCapability::TerminalAccess,
                    ],
                    None,
                ),
                AgentSoftware::CursorCli => (
                    "Cursor CLI".to_string(),
                    "Cursor's command-line agent".to_string(),
                    true,
                    vec![
                        AgentCapability::CodeGeneration,
                        AgentCapability::FileEditing,
                    ],
                    None,
                ),
                AgentSoftware::Goose => (
                    "Goose".to_string(),
                    "Block's Goose agent".to_string(),
                    true,
                    vec![
                        AgentCapability::CodeGeneration,
                        AgentCapability::FileEditing,
                        AgentCapability::TerminalAccess,
                        AgentCapability::AutonomousExecution,
                    ],
                    Some(AcpLaunchCommand {
                        binary: "goose".into(),
                        args: vec!["acp".to_string()],
                    }),
                ),
                AgentSoftware::Opencode => (
                    "OpenCode (ACP)".to_string(),
                    "OpenCode agent acting as an ACP server".to_string(),
                    false,
                    vec![
                        AgentCapability::CodeGeneration,
                        AgentCapability::FileEditing,
                        AgentCapability::TerminalAccess,
                    ],
                    Some(AcpLaunchCommand {
                        binary: "opencode".into(),
                        args: vec!["acp".to_string()],
                    }),
                ),
                AgentSoftware::Grok => (
                    "Grok Build".to_string(),
                    "xAI's Grok Build CLI agent".to_string(),
                    false,
                    vec![
                        AgentCapability::CodeGeneration,
                        AgentCapability::FileEditing,
                        AgentCapability::TerminalAccess,
                        AgentCapability::AutonomousExecution,
                    ],
                    None,
                ),
                AgentSoftware::MinimaxCode => (
                    "MiniMax Code".to_string(),
                    "MiniMax's MiniMax Code CLI agent".to_string(),
                    false,
                    vec![
                        AgentCapability::CodeGeneration,
                        AgentCapability::FileEditing,
                        AgentCapability::TerminalAccess,
                        AgentCapability::AutonomousExecution,
                    ],
                    Some(AcpLaunchCommand {
                        binary: "mcode".into(),
                        args: vec!["acp".to_string()],
                    }),
                ),
                AgentSoftware::Amp => (
                    "Amp Code".to_string(),
                    "Sourcegraph's Amp Code agent for autonomous AI coding".to_string(),
                    false,
                    vec![
                        AgentCapability::CodeGeneration,
                        AgentCapability::FileEditing,
                        AgentCapability::TerminalAccess,
                        AgentCapability::AutonomousExecution,
                    ],
                    None,
                ),
                AgentSoftware::AntiGravity => (
                    "AntiGravity CLI".to_string(),
                    "AntiGravity CLI agent with headless (--print) and native TUI modes."
                        .to_string(),
                    false,
                    vec![
                        AgentCapability::CodeGeneration,
                        AgentCapability::FileEditing,
                        AgentCapability::TerminalAccess,
                        AgentCapability::AutonomousExecution,
                    ],
                    None,
                ),
                _ => (
                    format!("{:?}", software),
                    format!("{} agent", software),
                    false,
                    vec![
                        AgentCapability::CodeGeneration,
                        AgentCapability::FileEditing,
                    ],
                    None,
                ),
            };

        // Create display name based on model
        let display_name = match software {
            AgentSoftware::Claude => match model.as_str() {
                ah_domain_types::model_defaults::identifiers::SONNET => {
                    "Claude Sonnet 4.5".to_string()
                }
                ah_domain_types::model_defaults::identifiers::HAIKU => {
                    "Claude Haiku 4.5".to_string()
                }
                // claude-code-acp returns "default" as the model ID for the most
                // capable model (currently Opus 4.6).
                ah_domain_types::model_defaults::identifiers::FABLE | "default" => {
                    "Claude Fable".to_string()
                }
                ah_domain_types::model_defaults::identifiers::OPUS => "Claude Opus".to_string(),
                // Older generations using full model identifiers
                ah_domain_types::model_defaults::identifiers::CLAUDE_3_5_SONNET_20241022 => {
                    "Claude Sonnet 3.5".to_string()
                }
                ah_domain_types::model_defaults::identifiers::CLAUDE_3_5_HAIKU_20241022 => {
                    "Claude Haiku 3.5".to_string()
                }
                _ => format!("{} {}", base_display_name, model),
            },
            AgentSoftware::Codex => {
                let (base, effort) = model
                    .split_once('/')
                    .map(|(base, effort)| (base, Some(effort)))
                    .unwrap_or((model.as_str(), None));

                let base_display = match base {
                    ah_domain_types::model_defaults::identifiers::GPT_5_4 => "GPT-5.4".to_string(),
                    ah_domain_types::model_defaults::identifiers::GPT_5_3_CODEX => {
                        "GPT-5.3 Codex".to_string()
                    }
                    ah_domain_types::model_defaults::identifiers::GPT_5_2_CODEX => {
                        "GPT-5.2 Codex".to_string()
                    }
                    ah_domain_types::model_defaults::identifiers::GPT_5_1_CODEX_MAX => {
                        "GPT-5.1 Codex (Max)".to_string()
                    }
                    ah_domain_types::model_defaults::identifiers::GPT_5_1_CODEX => {
                        "GPT-5.1 Codex (Optimized)".to_string()
                    }
                    ah_domain_types::model_defaults::identifiers::GPT_5_1_CODEX_MINI => {
                        "GPT-5.1 Codex (Mini)".to_string()
                    }
                    ah_domain_types::model_defaults::identifiers::GPT_5_1 => "GPT-5.1".to_string(),
                    ah_domain_types::model_defaults::identifiers::GPT_5_2 => "GPT-5.2".to_string(),
                    ah_domain_types::model_defaults::identifiers::GPT_5_1_CODEX_HIGH => {
                        "GPT-5.1 Codex (High)".to_string()
                    }
                    ah_domain_types::model_defaults::identifiers::GPT_5_1_CODEX_MEDIUM => {
                        "GPT-5.1 Codex (Medium)".to_string()
                    }
                    ah_domain_types::model_defaults::identifiers::GPT_5_1_CODEX_LOW => {
                        "GPT-5.1 Codex (Low)".to_string()
                    }
                    _ => format!("{} {}", base_display_name, base),
                };

                if let Some(effort) = effort {
                    let effort_label = match effort {
                        "xhigh" => "xhigh thinking",
                        other => other,
                    };
                    format!("{} ({})", base_display, effort_label)
                } else {
                    base_display
                }
            }
            AgentSoftware::Copilot => match model.as_str() {
                ah_domain_types::model_defaults::identifiers::CLAUDE_SONNET_4_5 => {
                    "GitHub Copilot (Claude Sonnet 4.5)".to_string()
                }
                ah_domain_types::model_defaults::identifiers::CLAUDE_SONNET_4 => {
                    "GitHub Copilot (Claude Sonnet 4)".to_string()
                }
                ah_domain_types::model_defaults::identifiers::CLAUDE_HAIKU_4_5 => {
                    "GitHub Copilot (Claude Haiku 4.5)".to_string()
                }
                ah_domain_types::model_defaults::identifiers::GPT_5 => {
                    "GitHub Copilot (GPT-5)".to_string()
                }
                ah_domain_types::model_defaults::identifiers::GPT_5_1 => {
                    "GitHub Copilot (GPT-5.1)".to_string()
                }
                ah_domain_types::model_defaults::identifiers::GPT_5_1_CODEX_MINI => {
                    "GitHub Copilot (GPT-5.1 Codex Mini)".to_string()
                }
                ah_domain_types::model_defaults::identifiers::GPT_5_1_CODEX => {
                    "GitHub Copilot (GPT-5.1 Codex)".to_string()
                }
                ah_domain_types::model_defaults::identifiers::GEMINI_3_PRO_PREVIEW => {
                    "GitHub Copilot (Gemini 3 Pro Preview)".to_string()
                }
                _ => format!("{} {}", base_display_name, model),
            },
            AgentSoftware::Opencode => {
                let model_name = model.strip_prefix("opencode/").unwrap_or(&model);
                format!("{} {}", base_display_name, model_name).trim().to_string()
            }
            AgentSoftware::Grok => match model.as_str() {
                ah_domain_types::model_defaults::identifiers::GROK_BUILD => {
                    "Grok Build".to_string()
                }
                ah_domain_types::model_defaults::identifiers::GROK_COMPOSER_2_5_FAST => {
                    "Grok Composer 2.5 Fast".to_string()
                }
                _ => format!("{} {}", base_display_name, model),
            },
            AgentSoftware::AntiGravity => format!("{} {}", base_display_name, model),
            _ => format!("{} {}", base_display_name, model),
        };

        // Use discovered launch command if provided, otherwise fallback to existing logic
        let final_launch_command = launch_cmd.or(acp_stdio_launch_command);

        AgentMetadata {
            agent: AgentSoftwareBuild {
                software,
                version: "latest".to_string(),
            },
            display_name,
            description,
            experimental,
            capabilities: AgentCapabilities {
                supported_models: vec![model.clone()],
                supports_multi_instance: false,
                supports_custom_settings: false,
                capabilities,
            },
            default_model: model,
            acp_stdio_launch_command: final_launch_command,
        }
    }
    fn trigger_background_refresh(&self) {
        if self
            .is_refreshing
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            let this = self.clone();
            tokio::spawn(async move {
                if let Ok(catalog) = this.build_local_catalog().await {
                    let cached = CachedCatalog {
                        catalog,
                        fetched_at: Instant::now(),
                    };
                    *this.cache.write().await = Some(cached);
                }
                this.is_refreshing.store(false, Ordering::SeqCst);
            });
        }
    }
}

#[async_trait]
impl AgentCatalogProvider for LocalAgentCatalog {
    async fn get_catalog(&self) -> AgentCatalogResult<ah_domain_types::AgentCatalog> {
        // Check cache first
        let needs_refresh = if let Some(cached) = self.cache.read().await.as_ref() {
            cached.fetched_at.elapsed() > self.config.cache_ttl
        } else {
            true
        };

        if needs_refresh {
            self.trigger_background_refresh();
        }

        // Return current cache (even if stale) or empty/default if nothing
        if let Some(cached) = self.cache.read().await.as_ref() {
            Ok(cached.catalog.clone())
        } else {
            // Should not happen due to new() initializing with default, but safe fallback
            Ok(RemoteAgentCatalog::default_catalog())
        }
    }

    async fn refresh(&self) -> AgentCatalogResult<ah_domain_types::AgentCatalog> {
        // Clear cache
        *self.cache.write().await = None;

        // Build fresh catalog
        // For refresh, we want to force wait for the update
        let catalog = self.build_local_catalog().await?;
        let cached = CachedCatalog {
            catalog: catalog.clone(),
            fetched_at: Instant::now(),
        };
        *self.cache.write().await = Some(cached);
        Ok(catalog)
    }

    async fn is_available(&self) -> bool {
        // Local catalog is always available (may discover no agents though)
        true
    }
}

#[async_trait]
impl AgentsEnumerator for LocalAgentCatalog {
    async fn enumerate_agents(&self) -> AgentCatalogResult<ah_domain_types::AgentCatalog> {
        self.get_catalog().await
    }

    async fn refresh(&self) -> AgentCatalogResult<ah_domain_types::AgentCatalog> {
        AgentCatalogProvider::refresh(self).await
    }
}

/// Trait for enumerating available agents
#[async_trait]
pub trait AgentsEnumerator: Send + Sync {
    /// Get all available agents
    async fn enumerate_agents(&self) -> AgentCatalogResult<ah_domain_types::AgentCatalog>;

    /// Refresh the agent catalog
    async fn refresh(&self) -> AgentCatalogResult<ah_domain_types::AgentCatalog>;
}

/// Mock agent enumerator for testing
#[derive(Debug)]
pub struct MockAgentsEnumerator {
    catalog: ah_domain_types::AgentCatalog,
}

impl MockAgentsEnumerator {
    pub fn new(catalog: ah_domain_types::AgentCatalog) -> Self {
        Self { catalog }
    }
}

#[async_trait]
impl AgentsEnumerator for MockAgentsEnumerator {
    async fn enumerate_agents(&self) -> AgentCatalogResult<ah_domain_types::AgentCatalog> {
        Ok(self.catalog.clone())
    }

    async fn refresh(&self) -> AgentCatalogResult<ah_domain_types::AgentCatalog> {
        Ok(self.catalog.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Refreshing the local catalog (what a dashboard does when it opens and
    /// again while it stays open) starts no program: an agent's stand-in, and
    /// that of an ACP wrapper, records every run whatever its arguments, and
    /// no refresh leaves a record. Each stand-in is still listed, with its own
    /// default model. `PATH`, the home and the agents' overrides are the
    /// test's own, so no agent of the host is in reach.
    ///
    /// Mutants: let `discover_models` probe over ACP and `opencode acp` is
    /// recorded; resolve the binary with `from_agent_type` and
    /// `claude --version` is.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn refreshing_the_catalog_starts_no_program() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let runs = dir.path().join("runs");
        let bin = dir.path().join("bin");
        let home = dir.path().join("home");
        for folder in [&bin, &home] {
            std::fs::create_dir(folder).expect("create a folder");
        }
        for name in [
            "claude",
            "claude-code-acp",
            "codex",
            "codex-acp",
            "opencode",
            "goose",
            "grok",
            "mcode",
        ] {
            let stand_in = bin.join(name);
            std::fs::write(
                &stand_in,
                format!(
                    "#!/bin/sh\necho \"{name} $*\" >> '{}'\necho 2.1.0\n",
                    runs.display()
                ),
            )
            .expect("write a stand-in");
            std::fs::set_permissions(&stand_in, std::fs::Permissions::from_mode(0o755))
                .expect("chmod a stand-in");
        }

        let changes = [
            ("PATH", Some(bin.as_os_str())),
            ("HOME", Some(home.as_os_str())),
            ("_AH_TEST_HOME", Some(home.as_os_str())),
            ("AH_CLAUDE_BINARY", None),
            ("AH_CODEX_BINARY", None),
            ("AH_MCODE_BINARY", None),
            ("AH_AGY_BINARY", None),
        ];
        let saved = changes.map(|(name, _)| (name, std::env::var_os(name)));
        // SAFETY: serialized with the other tests that touch the environment.
        unsafe {
            for (name, value) in changes {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }
        let catalog = LocalAgentCatalog::new(LocalAgentCatalogConfig {
            executable_paths: vec![],
            health_check_timeout: Duration::from_secs(5),
            query_third_party_apis: false,
            cache_ttl: Duration::from_secs(300),
            experimental_features: vec![ExperimentalFeature::Goose],
        });
        let first = AgentsEnumerator::refresh(&catalog).await;
        let again = AgentsEnumerator::refresh(&catalog).await;
        let recorded = std::fs::read_to_string(&runs).unwrap_or_default();
        // The control: a stand-in that is run does leave a record.
        let control = std::process::Command::new("/bin/sh")
            .arg(bin.join("opencode"))
            .arg("control")
            .stdout(std::process::Stdio::null())
            .status();
        // SAFETY: as above.
        unsafe {
            for (name, value) in saved {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }

        assert_eq!(recorded, "", "refreshing the catalog started a program");
        for built in [first, again] {
            let mut listed: Vec<_> = built
                .expect("the catalog builds")
                .agents
                .into_iter()
                .map(|agent| {
                    (
                        agent.agent.software.cli_arg().to_string(),
                        agent.default_model,
                    )
                })
                .collect();
            listed.sort();
            let expected = [
                AgentSoftware::Claude,
                AgentSoftware::Codex,
                AgentSoftware::Goose,
                AgentSoftware::Grok,
                AgentSoftware::MinimaxCode,
                AgentSoftware::Opencode,
            ];
            let mut expected = expected
                .map(|software| (software.cli_arg().to_string(), "default".to_string()))
                .to_vec();
            expected.sort();
            assert_eq!(listed, expected, "vacuity: each stand-in is listed");
        }
        assert!(control.expect("run a stand-in").success());
        assert_eq!(
            std::fs::read_to_string(&runs).expect("vacuity: a run is recorded"),
            "opencode control\n"
        );
    }

    /// MiniMax Code campaign M15: the default catalog lists MiniMax Code with
    /// the models 0.7.6 offers over ACP, `MiniMax-M3` the default, and `mcode
    /// acp` as the launch `ah agent models` probes.
    #[test]
    #[serial_test::parallel(env)]
    fn default_catalog_lists_minimax_code() {
        let catalog = RemoteAgentCatalog::default_catalog();
        let mcode = catalog
            .find_agent(&AgentSoftware::MinimaxCode, "latest")
            .expect("MiniMax Code is in the default catalog");
        assert_eq!(mcode.display_name, "MiniMax Code");
        assert_eq!(mcode.default_model, "MiniMax-M3");
        assert_eq!(
            mcode.capabilities.supported_models,
            vec!["MiniMax-M3".to_string(), "MiniMax-M3.1-Flash".to_string()]
        );
        let launch = mcode.acp_stdio_launch_command.as_ref().expect("ACP launch");
        assert_eq!(launch.binary, std::path::PathBuf::from("mcode"));
        assert_eq!(launch.args, vec!["acp".to_string()]);
    }

    /// The bridge's generic default uses the policy label; explicitly named
    /// older model families keep their own labels.
    #[test]
    #[serial_test::parallel(env)]
    fn acp_default_model_id_maps_to_claude_quality_default() {
        let config = LocalAgentCatalogConfig {
            executable_paths: vec![],
            health_check_timeout: Duration::from_secs(5),
            query_third_party_apis: false,
            cache_ttl: Duration::from_secs(300),
            experimental_features: vec![],
        };
        let catalog = LocalAgentCatalog::new(config);

        // Simulate the model IDs returned by claude-code-acp ACP probe:
        // "default", "sonnet", "haiku"
        let acp_model_ids = vec!["default", "sonnet", "haiku"];

        for model_id in &acp_model_ids {
            let model_info = crate::acp_probing::ModelInfo {
                model_id: model_id.to_string(),
                name: model_id.to_string(), // ACP name is irrelevant; display name comes from mapping
                description: None,
            };
            let metadata =
                catalog.create_agent_metadata_for_model(AgentSoftware::Claude, model_info, None);

            match *model_id {
                "default" => {
                    assert_eq!(
                        metadata.display_name, "Claude Fable",
                        "ACP model ID 'default' must map to 'Claude Fable'"
                    );
                }
                "sonnet" => {
                    assert_eq!(metadata.display_name, "Claude Sonnet 4.5");
                }
                "haiku" => {
                    assert_eq!(metadata.display_name, "Claude Haiku 4.5");
                }
                _ => unreachable!(),
            }
        }

        // Also verify the static fallback model ID "opus" still works
        let opus_info = crate::acp_probing::ModelInfo {
            model_id: "opus".to_string(),
            name: "Claude Fable".to_string(),
            description: None,
        };
        let metadata =
            catalog.create_agent_metadata_for_model(AgentSoftware::Claude, opus_info, None);
        assert_eq!(
            metadata.display_name, "Claude Opus",
            "Explicit model ID 'opus' must still map to 'Claude Opus'"
        );
    }
}
