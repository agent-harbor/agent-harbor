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
        let mut common = self.common;
        // Resolve a `--llm-api <alias>` (preset name or built-in) against the
        // user's [[llm-provider]] presets. Best-effort config load: a bad or
        // missing config falls back to built-in aliases only.
        let presets = crate::config::load_config(None, None, None)
            .map(|r| r.config.llm_provider().to_vec())
            .unwrap_or_default();
        common.resolve_llm_api_alias(&presets)?;
        // `ah code` is "like the direct agent launchers" (specs/CLI/code.md),
        // so its arguments after `--` follow the same rule: refused where the
        // launch has no agent command line, otherwise forwarded verbatim.
        if let Some(refusal) = crate::common_agent_flags::passthrough_args_refusal(
            &self.extra_args,
            common.passthrough_route(),
        ) {
            anyhow::bail!(refusal);
        }
        let mut args = common.into_agent_start_args(self.agent)?;
        if let Some(p) = self.prompt {
            args.prompt = Some(p);
        }
        args.passthrough_args = self.extra_args;
        args.run().await
    }
}
