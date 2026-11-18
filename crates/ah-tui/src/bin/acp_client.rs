// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CLI entrypoint for running the ACP client + Agent Activity TUI.

use ah_domain_types::AcpLaunchCommand;
use ah_tui::acp_client::{AcpClientConfig, run_acp_client};
use anyhow::Context;
use clap::Parser;
use std::path::PathBuf;

#[derive(Debug, Parser)]
struct Args {
    /// Full command used to launch the ACP-compliant agent
    #[arg(long = "acp-agent-cmd")]
    acp_agent_cmd: String,
    /// Optional model id to set for the ACP session (sent via `session/set_model`).
    #[arg(long)]
    model: Option<String>,
    /// Optional initial prompt
    #[arg(long)]
    prompt: Option<String>,
    /// Non-interactive mode: exit after first agent turn completes
    #[arg(long)]
    non_interactive: bool,
    /// Output format: text (TUI), json (JSON only), stream-json, basic-text
    #[arg(long, default_value = "text")]
    output_format: ah_domain_types::OutputFormat,
    /// Session-specific HOME directory for the ACP agent.
    ///
    /// When provided, the actual ACP agent binary (e.g., claude-code-acp, codex-acp)
    /// will be spawned with HOME set to this directory. This enables credential
    /// isolation per session.
    ///
    /// Note: This does NOT affect `ah tui acp-client` itself - it continues to use
    /// the user's actual HOME to discover its configuration files.
    #[arg(long = "session-home")]
    session_home: Option<PathBuf>,
    /// Path to task manager socket for direct event forwarding
    #[arg(long = "task-manager-socket", env = "AH_TASK_MANAGER_SOCKET")]
    task_manager_socket: Option<PathBuf>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let command = AcpLaunchCommand::from_command_string(&args.acp_agent_cmd)
        .map_err(anyhow::Error::msg)
        .context("invalid --acp-agent-cmd")?;
    run_acp_client(AcpClientConfig {
        acp_command: command,
        model_id: args.model,
        prompt: args.prompt,
        non_interactive: args.non_interactive,
        output_format: args.output_format,
        session_home: args.session_home,
        task_manager_socket: args.task_manager_socket,
        stdio_bridge: false,
    })
    .await
    .context("acp client failed")
}
