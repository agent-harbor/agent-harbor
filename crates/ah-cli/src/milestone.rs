// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout

//! `ah milestone` — Milestone file management commands.

use clap::{Args, Subcommand};
use std::path::{Path, PathBuf};

#[derive(Args)]
pub struct MilestoneArgs {
    #[command(subcommand)]
    pub command: MilestoneCommands,
}

#[derive(Subcommand)]
pub enum MilestoneCommands {
    /// Create a new milestone file with standard structure
    Create {
        /// Initiative name (used as filename: <NAME>.milestones.org)
        name: String,

        /// Directory to create the file in
        #[arg(long, default_value = "specs/Public")]
        dir: PathBuf,

        /// Number of initial milestone stubs
        #[arg(long, default_value = "3")]
        milestones: usize,
    },
}

pub async fn run(args: &MilestoneArgs, _repo_root: &Path) -> anyhow::Result<()> {
    match &args.command {
        MilestoneCommands::Create {
            name,
            dir,
            milestones,
        } => create_milestone_file(name, dir, *milestones),
    }
}

fn create_milestone_file(name: &str, dir: &Path, milestone_count: usize) -> anyhow::Result<()> {
    let filename = format!("{name}.milestones.org");
    let path = dir.join(&filename);

    if path.exists() {
        anyhow::bail!("File already exists: {}", path.display());
    }

    std::fs::create_dir_all(dir)?;

    let today = chrono::Utc::now().format("%Y-%m-%d");

    let mut content = format!(
        "\
#+TITLE: {name} Milestones

* Document
  :PROPERTIES:
  :next_steps: Define initiative goals and first milestone deliverables
  :last_updated: {today}
  :current_milestone: M0
  :status: active
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: TODO: Describe the high-level goals of this initiative
  :related_specs:
  :END:

  TODO: Describe the initiative and its context.

* Milestones

"
    );

    for i in 0..milestone_count {
        content.push_str(&format!(
            "\
** M{i}: TODO: Milestone title
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [ ] TODO: First deliverable

*** Verification
    - test_name: todo_test_{i}
      description: TODO
      status: pending

"
        ));
    }

    std::fs::write(&path, content)?;
    println!("Created: {}", path.display());
    println!("Edit the file to define your initiative goals and milestones.");

    Ok(())
}
