// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout

//! `ah review` — Review code changes using automated review agents.
//!
//! By default, reviews the currently modified files. If the working tree is
//! clean, reviews the last commit. Use `--commits` to specify a VCS revision
//! range.

use std::path::PathBuf;
use std::process::Command;

use clap::Args;

use ah_domain_types::AgentSoftware;

/// Review code changes using automated review agents
#[derive(Args, Clone)]
pub struct ReviewArgs {
    /// VCS revision range to review (e.g., HEAD~3..HEAD, a single SHA, or a
    /// branch name). Uses native VCS syntax. When omitted: reviews staged
    /// changes, then unstaged changes, then the last commit.
    #[arg(long)]
    pub commits: Option<String>,

    /// Comma-separated list of reviewer types to run.
    ///
    /// Available reviewers: goal-adherence, test-integrity, security,
    /// dependency-hygiene, architecture, duplication, performance,
    /// concurrency, idioms, compatibility, corner-cases, accessibility.
    ///
    /// Default: all non-conditional reviewers.
    #[arg(long, value_delimiter = ',')]
    pub reviewers: Option<Vec<String>>,

    /// Agent software to use for reviews
    #[arg(long, default_value = "claude")]
    pub agent: AgentSoftware,

    /// Model override
    #[arg(long)]
    pub model: Option<String>,

    /// Run reviewers in parallel
    #[arg(long)]
    pub parallel: bool,

    /// Directory for review JSON output files
    #[arg(long = "output-dir")]
    pub output_dir: Option<PathBuf>,
}

impl ReviewArgs {
    pub async fn run(self) -> anyhow::Result<()> {
        // 1. Determine what to review
        let diff = self.get_diff()?;

        if diff.trim().is_empty() {
            println!("No changes to review.");
            return Ok(());
        }

        let diff_stats = self.get_diff_stat()?;
        println!("Reviewing changes:\n{diff_stats}\n");

        // 2. Determine which reviewers to run
        let reviewers = self.resolve_reviewers();
        println!(
            "Running {} reviewer(s): {}",
            reviewers.len(),
            reviewers.join(", ")
        );

        // 3. For now, print what would be reviewed
        // Full implementation will launch review agents via AgentStartArgs
        // with the shared review harness prompt + reviewer-specific prompt + diff
        println!("\n--- Review Summary ---");
        println!("Agent: {}", self.agent.display_name());
        if let Some(ref model) = self.model {
            println!("Model: {model}");
        }
        println!(
            "Mode: {}",
            if self.parallel {
                "parallel"
            } else {
                "sequential"
            }
        );
        println!("Diff size: {} bytes", diff.len());
        println!(
            "\nNote: Full agent-driven review execution is not yet wired. \
             Use `ah agent start --agent {} --non-interactive --prompt '<review prompt>'` \
             to run individual reviewers manually.",
            self.agent.cli_arg()
        );

        Ok(())
    }

    /// Get the diff text to review.
    fn get_diff(&self) -> anyhow::Result<String> {
        if let Some(ref range) = self.commits {
            // Explicit commit range
            return run_git(&["diff", range]);
        }

        // Try staged changes first
        let staged = run_git(&["diff", "--cached"])?;
        if !staged.trim().is_empty() {
            return Ok(staged);
        }

        // Then unstaged changes
        let unstaged = run_git(&["diff"])?;
        if !unstaged.trim().is_empty() {
            return Ok(unstaged);
        }

        // Fall back to last commit
        run_git(&["diff", "HEAD~1..HEAD"])
    }

    /// Get a short stat summary of the diff.
    fn get_diff_stat(&self) -> anyhow::Result<String> {
        if let Some(ref range) = self.commits {
            return run_git(&["diff", "--stat", range]);
        }

        let staged = run_git(&["diff", "--cached", "--stat"])?;
        if !staged.trim().is_empty() {
            return Ok(staged);
        }

        let unstaged = run_git(&["diff", "--stat"])?;
        if !unstaged.trim().is_empty() {
            return Ok(unstaged);
        }

        run_git(&["diff", "--stat", "HEAD~1..HEAD"])
    }

    /// Resolve the list of reviewers to run.
    fn resolve_reviewers(&self) -> Vec<String> {
        if let Some(ref list) = self.reviewers {
            return list.clone();
        }

        // Default: all non-conditional reviewers
        vec![
            "goal-adherence".to_string(),
            "test-integrity".to_string(),
            "security".to_string(),
            "dependency-hygiene".to_string(),
            "architecture".to_string(),
            "duplication".to_string(),
            "idioms".to_string(),
            "compatibility".to_string(),
            "corner-cases".to_string(),
        ]
    }
}

/// Run a git command and capture stdout.
fn run_git(args: &[&str]) -> anyhow::Result<String> {
    let output = Command::new("git").args(args).output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("git {} failed: {}", args.join(" "), stderr.trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}
