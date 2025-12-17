// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent models listing command implementation
#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout
//!
//! This module provides the `ah agent models` command which lists available
//! models for a given agent type.
//!
//! Model information comes from the `AgentCatalog` which is the single source
//! of truth for agent metadata including supported models. For ACP agents at
//! runtime, model information can also be obtained through the ACP session
//! creation response (`SessionModelState`).
//!
//! # Model Sources
//!
//! - **AgentCatalog**: Static model information for all known agents
//! - **ACP session/new response**: Dynamic model information from ACP agents
//!   (returned in `SessionModelState` when creating a new session)

use ah_core::acp_probing::probe_agent_models;
use ah_core::agent_catalog::RemoteAgentCatalog;
use ah_domain_types::{AcpLaunchCommand, AgentSoftware, ModelInfo, OutputFormat};
use clap::Args;
use serde::{Deserialize, Serialize};

/// Result of listing models for an agent
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelsResult {
    /// Agent type
    pub agent: String,

    /// List of available models (as ModelInfo structs)
    pub models: Vec<ModelInfo>,

    /// Error message if model listing failed partially
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,

    /// Source of the model information
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// Agent models listing command arguments
#[derive(Args, Clone)]
pub struct AgentModelsArgs {
    /// Agent type to list models for
    #[arg(long, default_value = "claude")]
    pub agent: AgentSoftware,

    /// Output format: text (default), json
    #[arg(long, default_value = "text")]
    pub output_format: OutputFormat,

    /// Command to launch an external ACP-compliant agent (used when --agent acp)
    /// Examples: `mock-agent --scenario path.yaml`, `opencode acp`
    #[arg(long = "acp-agent-cmd", value_name = "CMD", env = "AH_ACP_AGENT_CMD")]
    pub acp_agent_cmd: Option<String>,
}

impl AgentModelsArgs {
    /// Run the models listing command
    pub async fn run(self) -> anyhow::Result<()> {
        let result = self.list_models().await?;

        match self.output_format {
            OutputFormat::Json | OutputFormat::StreamJson => {
                println!("{}", serde_json::to_string_pretty(&result)?);
            }
            OutputFormat::Text | OutputFormat::BasicText => {
                self.print_text_output(&result);
            }
        }

        Ok(())
    }

    /// List models for the configured agent using the AgentCatalog
    ///
    /// The AgentCatalog is the single source of truth for agent metadata
    /// including supported models. For ACP agents, we return the static
    /// model list from the catalog. Dynamic model listing via ACP session
    /// creation is handled separately (through the ACP server's session/new
    /// response which includes SessionModelState).
    async fn list_models(&self) -> anyhow::Result<ModelsResult> {
        // For ACP agents, check if a specific command was provided
        if self.agent == AgentSoftware::Acp {
            return self.list_acp_models().await;
        }

        // Get the default catalog
        let catalog = RemoteAgentCatalog::default_catalog();

        // Find the agent in the catalog
        // Note: We use "latest" as the version since the CLI typically uses latest versions
        let metadata = catalog.find_agent(&self.agent, "latest");

        match metadata {
            Some(agent_metadata) => {
                // Convert supported_models (Vec<String>) to Vec<ModelInfo>
                let models: Vec<ModelInfo> = agent_metadata
                    .capabilities
                    .supported_models
                    .iter()
                    .map(|model_id| {
                        let is_default = model_id == &agent_metadata.default_model;
                        ModelInfo::new(model_id.clone())
                            .with_default(is_default)
                            .with_name(self.format_model_name(model_id))
                    })
                    .collect();

                Ok(ModelsResult {
                    agent: format!("{:?}", self.agent).to_lowercase(),
                    models,
                    error: None,
                    source: Some("catalog".to_string()),
                })
            }
            None => Ok(ModelsResult {
                agent: format!("{:?}", self.agent).to_lowercase(),
                models: vec![],
                error: Some(format!(
                    "Agent {:?} not found in catalog. This may be an experimental agent that requires enabling.",
                    self.agent
                )),
                source: None,
            }),
        }
    }

    /// Format a model ID into a human-readable name
    fn format_model_name(&self, model_id: &str) -> String {
        // Simple formatting: capitalize and replace hyphens with spaces
        model_id
            .split('-')
            .map(|part| {
                let mut chars: Vec<char> = part.chars().collect();
                if !chars.is_empty() {
                    chars[0] = chars[0].to_uppercase().next().unwrap_or(chars[0]);
                }
                chars.into_iter().collect::<String>()
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// List models for ACP agents by probing them via the ACP protocol
    ///
    /// This spawns a brief ACP session with the agent to retrieve its available
    /// models from the `session/new` response's `SessionModelState`. The session
    /// is immediately terminated after obtaining the model list.
    async fn list_acp_models(&self) -> anyhow::Result<ModelsResult> {
        let acp_cmd = match &self.acp_agent_cmd {
            Some(cmd) => cmd.clone(),
            None => {
                return Ok(ModelsResult {
                    agent: "acp".to_string(),
                    models: vec![],
                    error: Some(
                        "No ACP agent command specified. Use --acp-agent-cmd to specify the agent."
                            .to_string(),
                    ),
                    source: None,
                });
            }
        };

        // Parse the ACP command
        let launch_cmd = AcpLaunchCommand::from_command_string(&acp_cmd)
            .map_err(|e| anyhow::anyhow!("Invalid --acp-agent-cmd: {}", e))?;

        // Probe the agent to get available models
        // This creates a brief session, retrieves the model list, and terminates
        let binary_name = launch_cmd
            .binary
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "acp".to_string());

        match probe_agent_models(&launch_cmd, &binary_name).await {
            Ok((probed_models, agent_name)) => {
                if probed_models.is_empty() {
                    return Ok(ModelsResult {
                        agent: agent_name.unwrap_or_else(|| "acp".to_string()),
                        models: vec![],
                        error: Some(
                            "Agent returned no models. The agent may not support model listing."
                                .to_string(),
                        ),
                        source: Some("acp-probe".to_string()),
                    });
                }

                // Convert from acp_probing::ModelInfo to ah_domain_types::ModelInfo
                let models: Vec<ModelInfo> = probed_models
                    .into_iter()
                    .enumerate()
                    .map(|(idx, m)| {
                        ModelInfo::new(m.model_id)
                            .with_name(m.name)
                            .with_default(idx == 0) // First model is typically the default
                            .with_description_opt(m.description)
                    })
                    .collect();

                Ok(ModelsResult {
                    agent: agent_name.unwrap_or_else(|| "acp".to_string()),
                    models,
                    error: None,
                    source: Some("acp-probe".to_string()),
                })
            }
            Err(e) => Ok(ModelsResult {
                agent: "acp".to_string(),
                models: vec![],
                error: Some(format!("Failed to probe ACP agent: {}", e)),
                source: Some("acp-probe".to_string()),
            }),
        }
    }

    /// Print human-readable text output
    fn print_text_output(&self, result: &ModelsResult) {
        println!("Agent: {}", result.agent);
        println!();

        if let Some(error) = &result.error {
            println!("Note: {}", error);
            println!();
        }

        if result.models.is_empty() {
            if result.error.is_none() {
                println!("No models available.");
            }
            return;
        }

        println!("Available models:");
        println!();

        for model in &result.models {
            let default_marker = if model.is_default { " (default)" } else { "" };
            let name = model.name.as_deref().unwrap_or(&model.id);

            println!("  {}{}", name, default_marker);
            println!("    ID: {}", model.id);

            if let Some(provider) = &model.provider {
                println!("    Provider: {}", provider);
            }

            if let Some(description) = &model.description {
                println!("    Description: {}", description);
            }

            if let Some(context_window) = model.context_window {
                println!("    Context window: {} tokens", context_window);
            }

            println!();
        }

        if let Some(source) = &result.source {
            println!("Source: {}", source);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_model_info_builder() {
        let model = ModelInfo::new("claude-sonnet-4.5")
            .with_name("Claude Sonnet 4.5")
            .with_provider("anthropic")
            .with_default(true)
            .with_context_window(200000);

        assert_eq!(model.id, "claude-sonnet-4.5");
        assert_eq!(model.name, Some("Claude Sonnet 4.5".to_string()));
        assert_eq!(model.provider, Some("anthropic".to_string()));
        assert!(model.is_default);
        assert_eq!(model.context_window, Some(200000));
    }

    #[test]
    fn test_models_result_serialization() {
        let result = ModelsResult {
            agent: "claude".to_string(),
            models: vec![
                ModelInfo::new("claude-sonnet-4.5").with_default(true),
                ModelInfo::new("claude-opus-4.5"),
            ],
            error: None,
            source: Some("catalog".to_string()),
        };

        let json = serde_json::to_string_pretty(&result).unwrap();
        assert!(json.contains("claude-sonnet-4.5"));
        assert!(json.contains("claude-opus-4.5"));
    }

    #[test]
    fn test_format_model_name() {
        let args = AgentModelsArgs {
            agent: AgentSoftware::Claude,
            output_format: OutputFormat::Text,
            acp_agent_cmd: None,
        };

        assert_eq!(args.format_model_name("sonnet"), "Sonnet");
        assert_eq!(args.format_model_name("claude-sonnet"), "Claude Sonnet");
        assert_eq!(
            args.format_model_name("claude-sonnet-4.5"),
            "Claude Sonnet 4.5"
        );
    }

    #[tokio::test]
    async fn test_list_models_for_claude() {
        let args = AgentModelsArgs {
            agent: AgentSoftware::Claude,
            output_format: OutputFormat::Text,
            acp_agent_cmd: None,
        };

        let result = args.list_models().await.unwrap();
        assert_eq!(result.agent, "claude");
        assert!(result.error.is_none());
        assert!(!result.models.is_empty());
        assert_eq!(result.source, Some("catalog".to_string()));
    }
}
