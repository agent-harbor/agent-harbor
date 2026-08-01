#![allow(dead_code)]
#![allow(unused_imports)]
#![allow(dead_code)]
#![allow(unused_imports)]
// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah design` — Visual design orchestrator.

#![allow(clippy::disallowed_methods)] // CLI commands intentionally print to stdout/stderr

use clap::Args;
use std::path::PathBuf;
use tracing::warn;

#[derive(Args, Clone)]
pub struct DesignArgs {
    /// What to design (e.g. logo, website).
    #[arg(value_name = "TARGET")]
    pub target: String,

    /// Task description / creative brief.
    #[arg(trailing_var_arg = true)]
    pub description: Vec<String>,

    /// Agents to use for implementation (can be specified multiple times, like in ah task)
    #[arg(long)]
    pub agent: Vec<String>,

    /// Agent to use for the manager (default: claude)
    #[arg(long, default_value = "claude")]
    pub manager: String,

    /// Model override for the manager
    #[arg(long)]
    pub model: Option<String>,

    /// Workspace path
    #[arg(long)]
    pub workspace: Option<PathBuf>,

    /// Dry-run: show what the manager would do without executing
    #[arg(long)]
    pub dry_run: bool,

    /// Working copy mode for the implementation agents
    #[arg(long)]
    pub working_copy: Option<String>,

    /// Filesystem snapshots provider
    #[arg(long)]
    pub fs_snapshots: Option<String>,

    /// Non-interactive mode (agent exits after single turn)
    #[arg(long)]
    pub non_interactive: bool,
}

/// Resolve the path to the currently-running `ah` executable.

impl DesignArgs {
    pub async fn run(self, config: &crate::config::Config) -> anyhow::Result<()> {
        let mut exec_args = vec![];
        exec_args.push(self.target.to_string());
        if !self.description.is_empty() {
            let p = self.description.join(" ");
            exec_args.push(p);
        }

        let exec = crate::exec_cmd::ExecArgs {
            workflow: "design".to_string(),
            args: exec_args,
            rest: Default::default(),
        };
        let repo_root = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
        exec.run(&repo_root, config).await
    }
}
