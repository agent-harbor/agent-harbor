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
    /// Examples: `mock-agent --scenario path.yaml`, `opencode-local acp`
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

    /// List models for the configured agent
    ///
    /// Model listing prefers ACP probing when available:
    /// 1. If `--acp-agent-cmd` is provided, use that command
    /// 2. If the agent has `acp_stdio_launch_command` in the catalog, use ACP probing
    /// 3. Fall back to static catalog information
    ///
    /// ACP probing provides dynamic, accurate model lists directly from the agent,
    /// while catalog information is static and may be outdated.
    async fn list_models(&self) -> anyhow::Result<ModelsResult> {
        // For explicit ACP agents, require a command
        if self.agent == AgentSoftware::Acp {
            return self.list_acp_models().await;
        }

        // Get the default catalog to check for ACP support
        let catalog = RemoteAgentCatalog::default_catalog();
        let metadata = catalog.find_agent(&self.agent, "latest");

        // Determine the ACP launch command to use:
        // 1. Explicit --acp-agent-cmd takes priority
        // 2. Otherwise use the agent's acp_stdio_launch_command from catalog
        let acp_launch_cmd = if let Some(cmd) = &self.acp_agent_cmd {
            Some(
                AcpLaunchCommand::from_command_string(cmd)
                    .map_err(|e| anyhow::anyhow!("Invalid --acp-agent-cmd: {}", e))?,
            )
        } else {
            metadata.as_ref().and_then(|m| m.acp_stdio_launch_command.clone())
        };

        // If ACP is available, prefer probing for dynamic model list
        if let Some(launch_cmd) = acp_launch_cmd {
            let binary_name = launch_cmd
                .binary
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| self.agent.cli_arg().to_string());

            match probe_unless_another_program(&launch_cmd, &binary_name).await {
                Ok((probed_models, agent_name)) => {
                    if !probed_models.is_empty() {
                        // ACP probing succeeded with models
                        let models: Vec<ModelInfo> = probed_models
                            .into_iter()
                            .enumerate()
                            .map(|(idx, m)| {
                                ModelInfo::new(m.model_id)
                                    .with_name(m.name)
                                    .with_default(idx == 0)
                                    .with_description_opt(m.description)
                            })
                            .collect();

                        return Ok(ModelsResult {
                            agent: agent_name
                                .unwrap_or_else(|| format!("{:?}", self.agent).to_lowercase()),
                            models,
                            error: None,
                            source: Some("acp-probe".to_string()),
                        });
                    }
                    // ACP returned empty models - fall through to catalog
                }
                Err(e) => {
                    // ACP probing failed - log and fall through to catalog
                    tracing::debug!("ACP probing failed, falling back to catalog: {}", e);
                }
            }
        }

        // Fall back to catalog information
        match metadata {
            Some(agent_metadata) => {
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

        match probe_unless_another_program(&launch_cmd, &binary_name).await {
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
            // An empty listing is the case where the non-authoritative caveat
            // matters most: it must not be read as "this agent has no usable
            // models", so emit the note here too rather than returning first.
            Self::print_entitlement_note();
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

        Self::print_entitlement_note();
    }

    /// Per `specs/CLI.md` "ah agent models": this listing comes from the
    /// built-in catalog or an ACP probe, neither of which queries the vendor
    /// backend for the credential in use. It is a discovery aid, not an
    /// allow-list -- `--model` is passed through verbatim, so an unlisted model
    /// may still resolve, and a listed one may not be entitled.
    ///
    /// Text output only; the JSON path stays machine-parseable.
    fn print_entitlement_note() {
        println!();
        println!(
            "Note: not authoritative for account entitlement -- an unlisted model may still \
             be valid (--model is passed through verbatim)."
        );
    }
}

/// The ACP model probe, unless the command runs what Agent Harbor takes for
/// Cursor CLI and its program does not answer as Cursor CLI
/// (`ah_agents::agent_init::refuse_another_program_named_cursor_agent`): that
/// is a failed probe, and nothing else is started.
async fn probe_unless_another_program(
    launch_cmd: &AcpLaunchCommand,
    binary_name: &str,
) -> anyhow::Result<(Vec<ah_core::acp_probing::ModelInfo>, Option<String>)> {
    let checked = ah_agents::agent_init::refuse_another_program_named_cursor_agent(
        launch_cmd,
        &ah_agents::agent_init::AgentInitConfig::new(),
    )
    .await?;
    probe_agent_models(&checked, binary_name).await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tests ModelInfo builder pattern sets all fields correctly.
    #[test]
    #[serial_test::parallel(env)]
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

    /// Verifies ModelsResult serializes to JSON with expected structure.
    #[test]
    #[serial_test::parallel(env)]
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

    /// Tests format_model_name capitalizes hyphen-separated words.
    #[test]
    #[serial_test::parallel(env)]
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

    /// Tests list_models returns valid models for Claude agent.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_list_models_for_claude() {
        let args = AgentModelsArgs {
            agent: AgentSoftware::Claude,
            output_format: OutputFormat::Text,
            acp_agent_cmd: None,
        };

        let result = args.list_models().await.unwrap();
        // Agent name depends on whether ACP probing succeeded (returns agent's self-reported name)
        // or fell back to catalog (returns "claude")
        assert!(
            result.agent == "claude" || result.agent.contains("claude"),
            "Expected agent name to contain 'claude', got: {}",
            result.agent
        );
        assert!(result.error.is_none());
        assert!(!result.models.is_empty());
        // Source is either "acp-probe" (if claude-code-acp is available) or "catalog"
        assert!(
            result.source == Some("catalog".to_string())
                || result.source == Some("acp-probe".to_string()),
            "Expected source to be 'catalog' or 'acp-probe', got: {:?}",
            result.source
        );
    }

    /// Tests Grok Build model listing uses the deterministic catalog fallback.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_list_models_for_grok() {
        let args = AgentModelsArgs {
            agent: AgentSoftware::Grok,
            output_format: OutputFormat::Text,
            acp_agent_cmd: None,
        };

        let result = args.list_models().await.unwrap();
        let model_ids: Vec<_> = result.models.iter().map(|model| model.id.as_str()).collect();

        assert_eq!(result.agent, "grok");
        assert_eq!(result.source, Some("catalog".to_string()));
        assert!(result.error.is_none());
        assert!(
            model_ids.contains(&"grok-build"),
            "`ah agent models --agent grok` must list the default Grok Build model"
        );
        assert!(
            model_ids.contains(&"grok-composer-2.5-fast"),
            "`ah agent models --agent grok` must list Grok's fast composer model"
        );
        assert!(
            result.models.iter().any(|model| model.id == "grok-build" && model.is_default),
            "grok-build must be marked as the default model"
        );
    }
}
