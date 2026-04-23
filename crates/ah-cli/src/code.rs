// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah code` — Launch a coding/implementation agent.
//!
//! Shorthand for starting an agent with the native task executor, defaulting
//! to Claude if no agent is specified.

use clap::Args;

use ah_domain_types::AgentSoftware;

use crate::common_agent_flags::CommonAgentFlags;

/// Launch a coding/implementation agent
#[derive(Args, Clone)]
#[command(trailing_var_arg = true)]
pub struct CodeArgs {
    /// Task prompt (optional in interactive mode, required with --non-interactive)
    pub prompt: Option<String>,

    /// Agent type to use (default: claude)
    #[arg(long, default_value = "claude")]
    pub agent: AgentSoftware,

    #[command(flatten)]
    pub common: CommonAgentFlags,

    /// Additional arguments passed directly to the agent CLI (after --)
    #[arg(last = true)]
    pub extra_args: Vec<String>,
}

impl CodeArgs {
    pub async fn run(self) -> anyhow::Result<()> {
        let mut args = self.common.into_agent_start_args(self.agent)?;
        if let Some(p) = self.prompt {
            args.prompt = Some(p);
        }
        if !self.extra_args.is_empty() {
            let extra = self.extra_args.join(" ");
            args.agent_flags = Some(match args.agent_flags {
                Some(existing) => format!("{existing} {extra}"),
                None => extra,
            });
        }
        args.run().await
    }
}
