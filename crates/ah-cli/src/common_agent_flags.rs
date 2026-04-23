// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared agent flags and MCP convenience flag definitions.
//!
//! These structs are reused across direct agent launcher commands (`ah codex`,
//! `ah claude`, …), `ah code`, and `ah review` to avoid duplicating common
//! flag definitions.

use std::path::PathBuf;

use clap::Args;

use ah_domain_types::mcp::{McpServerConfig, McpTransportType};
use ah_domain_types::{AgentSoftware, OutputFormat};

use crate::agent::start::AgentStartArgs;
use crate::tui::FsSnapshotsType;

// ---------------------------------------------------------------------------
// MCP convenience flags
// ---------------------------------------------------------------------------

/// Well-known MCP servers that can be enabled with short boolean flags.
#[derive(Args, Clone, Debug, Default)]
pub struct McpConvenienceFlags {
    /// Add Puppeteer MCP server (browser automation)
    #[arg(long)]
    pub puppeteer: bool,

    /// Add GitHub MCP server
    #[arg(long)]
    pub github: bool,

    /// Add Context7 MCP server (library documentation)
    #[arg(long)]
    pub context7: bool,

    /// Add Linear MCP server (issue tracker)
    #[arg(long)]
    pub linear: bool,

    /// Add Jira / Atlassian MCP server (issue tracker)
    #[arg(long)]
    pub jira: bool,

    /// Add Slack MCP server
    #[arg(long)]
    pub slack: bool,

    /// Add Discord MCP server
    #[arg(long)]
    pub discord: bool,

    /// Add Microsoft Teams MCP server
    #[arg(long)]
    pub teams: bool,
}

impl McpConvenienceFlags {
    /// Convert enabled flags into a list of `McpServerConfig` entries.
    pub fn to_mcp_servers(&self) -> Vec<McpServerConfig> {
        let mut servers = Vec::new();

        if self.puppeteer {
            servers.push(npx_server(
                "puppeteer",
                "@anthropic-ai/mcp-server-puppeteer",
            ));
        }
        if self.github {
            servers.push(npx_server("github", "@modelcontextprotocol/server-github"));
        }
        if self.context7 {
            servers.push(npx_server("context7", "@anthropic-ai/mcp-server-context7"));
        }
        if self.linear {
            servers.push(npx_server("linear", "@anthropic-ai/mcp-server-linear"));
        }
        if self.jira {
            servers.push(npx_server("jira", "@anthropic-ai/mcp-server-atlassian"));
        }
        if self.slack {
            servers.push(npx_server("slack", "@anthropic-ai/mcp-server-slack"));
        }
        if self.discord {
            servers.push(npx_server("discord", "@anthropic-ai/mcp-server-discord"));
        }
        if self.teams {
            servers.push(npx_server("teams", "@anthropic-ai/mcp-server-teams"));
        }

        servers
    }
}

/// Helper: build a stdio-transport MCP server launched via `npx -y <package>`.
fn npx_server(name: &str, package: &str) -> McpServerConfig {
    McpServerConfig {
        name: name.to_string(),
        transport_type: McpTransportType::Stdio,
        command: Some("npx".to_string()),
        args: Some(vec!["-y".to_string(), package.to_string()]),
        url: None,
        env: None,
        headers: None,
        timeout: None,
        tools: None,
    }
}

// ---------------------------------------------------------------------------
// Common agent flags
// ---------------------------------------------------------------------------

/// Flags shared across all direct agent launcher commands.
#[derive(Args, Clone, Debug)]
pub struct CommonAgentFlags {
    /// Model to use for the agent
    #[arg(long)]
    pub model: Option<String>,

    /// Custom prompt text
    #[arg(long, value_name = "TEXT")]
    pub prompt: Option<String>,

    /// Launch the ACP (Agent Control Protocol) flavour of the agent.
    ///
    /// Only supported by agents with native ACP support: Codex, Claude,
    /// Opencode, Goose. Errors for agents without ACP support.
    #[arg(long)]
    pub acp: bool,

    /// Enable sandbox mode
    #[arg(long)]
    pub sandbox: bool,

    /// Path to MCP configuration file (JSON format)
    #[arg(long = "mcp-config", value_name = "PATH")]
    pub mcp_config: Option<PathBuf>,

    /// Credential account to use for authentication
    #[arg(long, value_name = "NAME")]
    pub account: Option<String>,

    /// Custom LLM API URI
    #[arg(long, value_name = "URI")]
    pub llm_api: Option<String>,

    /// API key for custom LLM API
    #[arg(long, value_name = "KEY")]
    pub llm_api_key: Option<String>,

    /// Non-interactive mode: agent executes a single turn and exits
    #[arg(long)]
    pub non_interactive: bool,

    /// Working directory for agent execution
    #[arg(long)]
    pub cwd: Option<PathBuf>,

    /// Enable web search capabilities
    #[arg(long)]
    pub web: bool,

    /// Enable desktop automation session.
    /// Use without a value for auto-allocation, or specify a session name.
    #[arg(long, value_name = "NAME", num_args = 0..=1, default_missing_value = "auto")]
    pub desktop: Option<String>,

    /// Enable browser automation with the named profile (default: "default")
    #[arg(long, value_name = "PROFILE", num_args = 0..=1, default_missing_value = "default")]
    pub browser: Option<String>,

    /// MCP convenience flags (--puppeteer, --github, --context7, etc.)
    #[command(flatten)]
    pub mcp: McpConvenienceFlags,
}

impl CommonAgentFlags {
    /// Convert these common flags into a full `AgentStartArgs` for the given agent type.
    ///
    /// Returns `Err` if `--acp` is requested but the agent doesn't support it.
    pub fn into_agent_start_args(self, agent: AgentSoftware) -> anyhow::Result<AgentStartArgs> {
        let (effective_agent, acp_agent_cmd) = if self.acp {
            if !agent.supports_acp() {
                anyhow::bail!(
                    "--acp is not supported for {}. Agents with ACP support: Codex, Claude, Opencode, Goose",
                    agent.display_name()
                );
            }
            (AgentSoftware::Acp, Some(agent.to_acp_command_string()))
        } else {
            (agent, None)
        };

        // Collect MCP servers from convenience flags
        let mcp_servers = self.mcp.to_mcp_servers();

        Ok(AgentStartArgs {
            agent: effective_agent,
            account: self.account,
            output_format: OutputFormat::Text,
            non_interactive: self.non_interactive,
            agent_ui_style: ah_domain_types::AgentUiStyle::Native,
            strict_output_spec: false,
            llm_api: self.llm_api,
            llm_api_key: self.llm_api_key,
            llm_api_proxy_url: None,
            working_copy: ah_fs_snapshots::WorkingCopyMode::Auto,
            fs_snapshots: FsSnapshotsType::Auto,
            cwd: self.cwd,
            acp_agent_cmd,
            from_snapshot: None,
            starting_point: None,
            sandbox: self.sandbox,
            sandbox_type: "local".to_string(),
            vm_orchestrator: "auto".to_string(),
            vm_name: None,
            allow_network: None,
            allow_containers: None,
            allow_kvm: None,
            seccomp: None,
            seccomp_debug: None,
            allow_web_search: self.web,
            model: self.model,
            codex_model: None,
            copilot_model: None,
            claude_model: None,
            gemini_model: None,
            mount_rw: Vec::new(),
            overlay: Vec::new(),
            prompt: self.prompt,
            agent_flags: None,
            mcp_config: self.mcp_config,
            task_manager_socket: None,
            session_id: None,
            task_executor: ah_domain_types::TaskExecutorEngine::Native,
            nodejs_interpreter: "auto".to_string(),
            with_desktop: self.desktop,
            allow_desktop_sharing: false,
            use_desktop_skill: false,
            extra_mcp_servers: mcp_servers,
        })
    }
}
