// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah design` — Visual design orchestrator.
//!
//! Thin front-end over the `design` workflow script: it normalises the CLI
//! flags and hands them to the Generalized Workflow Engine (see
//! [`crate::exec_cmd`]), which routes to either the agentic Manager playbook
//! (`ah-lib/agents/manager/design/<target>.md`) or the rigid design loop.

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout/stderr

use clap::Args;
use std::path::PathBuf;

/// Loop mode for `ah design`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum DesignLoopMode {
    /// The deterministic single-round design loop.
    Rigid,
    /// A Manager agent orchestrates the campaign live (default).
    Agentic,
}

impl DesignLoopMode {
    fn as_str(self) -> &'static str {
        match self {
            DesignLoopMode::Rigid => "rigid",
            DesignLoopMode::Agentic => "agentic",
        }
    }
}

#[derive(Args, Clone)]
#[command(
    about = "Design visual assets and websites via a Manager Agent",
    after_help = r#"EXAMPLES:
    # Explore logo concepts with a Manager-driven campaign (default)
    ah design logo "A deep-tech mark for a filesystem snapshotting product"

    # Website prototypes from two competing agents
    ah design website --agent claude --agent codex "Marketing site for Agent Harbor"
"#
)]
pub struct DesignArgs {
    /// What to design (e.g. logo, website).
    #[arg(value_name = "TARGET")]
    pub target: String,

    /// Task description / creative brief.
    #[arg(trailing_var_arg = true)]
    pub description: Vec<String>,

    /// Loop mode: `agentic` (default) has a Manager agent drive the campaign;
    /// `rigid` runs the deterministic single-round design loop.
    #[arg(long = "loop", value_enum, default_value = "agentic")]
    pub loop_mode: DesignLoopMode,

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

    /// Style direction to explore (repeatable). Defaults to the target's
    /// directions from the Manager playbook.
    #[arg(long, value_name = "NAME")]
    pub styles: Vec<String>,

    /// How many concepts to explore concurrently (ignored when `--styles` is given).
    #[arg(long, value_name = "COUNT")]
    pub concepts: Option<usize>,

    /// Visual-iteration rounds per concept before the loop stops chasing the bar.
    #[arg(long, value_name = "COUNT")]
    pub max_rounds: Option<usize>,

    /// Review score (1-10) a concept must reach before it is offered.
    #[arg(long, value_name = "SCORE")]
    pub score_threshold: Option<u8>,

    /// Directory the concept previews are written to and served from.
    #[arg(long, value_name = "DIR")]
    pub content_dir: Option<PathBuf>,
}

impl DesignArgs {
    pub async fn run(
        self,
        config: &crate::config::Config,
        ah_lib: &ah_lib_loader::AhLib,
    ) -> anyhow::Result<()> {
        let mut exec_args = vec![self.target.clone()];

        if !self.description.is_empty() {
            exec_args.push(self.description.join(" "));
        }

        exec_args.push(format!("--loop={}", self.loop_mode.as_str()));
        exec_args.push(format!("--manager={}", self.manager));

        for agent in &self.agent {
            exec_args.push(format!("--agent={agent}"));
        }
        if let Some(model) = &self.model {
            exec_args.push(format!("--model={model}"));
        }
        if let Some(workspace) = &self.workspace {
            exec_args.push(format!("--workspace={}", workspace.to_string_lossy()));
        }
        if let Some(working_copy) = &self.working_copy {
            exec_args.push(format!("--working-copy={working_copy}"));
        }
        if let Some(fs_snapshots) = &self.fs_snapshots {
            exec_args.push(format!("--fs-snapshots={fs_snapshots}"));
        }
        if self.dry_run {
            exec_args.push("--dry-run".to_string());
        }
        if self.non_interactive {
            exec_args.push("--non-interactive".to_string());
        }
        for style in &self.styles {
            exec_args.push(format!("--styles={style}"));
        }
        if let Some(concepts) = self.concepts {
            exec_args.push(format!("--concepts={concepts}"));
        }
        if let Some(rounds) = self.max_rounds {
            exec_args.push(format!("--max-rounds={rounds}"));
        }
        if let Some(score) = self.score_threshold {
            exec_args.push(format!("--score-threshold={score}"));
        }
        if let Some(dir) = &self.content_dir {
            exec_args.push(format!("--content-dir={}", dir.to_string_lossy()));
        }

        // A design campaign spawns sub-sessions, so it does need the
        // orchestration daemon.
        let exec = crate::exec_cmd::ExecArgs {
            workflow: "design".to_string(),
            args: exec_args,
            rest: Default::default(),
            no_daemon: false,
        };
        let repo_root = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
        exec.run(&repo_root, config, ah_lib).await
    }
}
