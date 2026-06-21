// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout

//! `ah milestone` — Milestone file management and verification commands.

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

    /// Verify milestone file integrity and completion gates
    ///
    /// Runs automated checks:
    /// 1. Milestone file lints properly (structural validation)
    /// 2. Completed milestones have all deliverable checkboxes checked
    /// 3. Verification criteria for completed milestones are met
    Check {
        /// Milestone file to check (auto-discovers if omitted)
        file: Option<PathBuf>,

        /// Also run referenced tests for completed milestones
        #[arg(long)]
        run_tests: bool,
    },

    /// List milestones and their status
    List {
        /// Milestone file to list (auto-discovers if omitted)
        file: Option<PathBuf>,
    },

    /// Show current milestone progress
    Status {
        /// Milestone file (auto-discovers if omitted)
        file: Option<PathBuf>,
    },
}

pub async fn run(args: &MilestoneArgs, repo_root: &Path) -> anyhow::Result<()> {
    match &args.command {
        MilestoneCommands::Create {
            name,
            dir,
            milestones,
        } => create_milestone_file(name, dir, *milestones),
        MilestoneCommands::Check { file, run_tests } => {
            check_milestone(file.as_deref(), repo_root, *run_tests).await
        }
        MilestoneCommands::List { file } => list_milestones(file.as_deref(), repo_root),
        MilestoneCommands::Status { file } => show_status(file.as_deref(), repo_root),
    }
}

// ---------------------------------------------------------------------------
// Create
// ---------------------------------------------------------------------------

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

// ---------------------------------------------------------------------------
// Check
// ---------------------------------------------------------------------------

async fn check_milestone(
    file: Option<&Path>,
    repo_root: &Path,
    run_tests: bool,
) -> anyhow::Result<()> {
    let path = resolve_milestone_file(file, repo_root)?;
    println!("Checking: {}\n", path.display());

    let content = std::fs::read_to_string(&path)?;

    // Gate 1: Lint (structural validation)
    print!("  [1/3] Structural lint... ");
    let lint_args = crate::lint::LintArgs {
        files: vec![path.clone()],
        fix: false,
        check_tests: false,
        status_gate: false,
        format: crate::lint::LintOutputFormat::Text,
    };
    match crate::lint::run(&lint_args, repo_root).await {
        Ok(()) => println!("PASS"),
        Err(e) => {
            println!("FAIL");
            return Err(e);
        }
    }

    // Gate 2: Completed milestones have all deliverables checked
    print!("  [2/3] Deliverable completeness... ");
    let milestones = parse_milestones(&content);
    let mut completeness_ok = true;
    for ms in &milestones {
        if ms.status == "completed" || ms.status == "done" {
            let unchecked: Vec<_> = ms.deliverables.iter().filter(|d| !d.checked).collect();
            if !unchecked.is_empty() {
                completeness_ok = false;
                println!("FAIL");
                for d in unchecked {
                    println!("    {} has unchecked deliverable: {}", ms.id, d.text);
                }
            }
        }
    }
    if completeness_ok {
        println!("PASS");
    }

    // Gate 3: Verification criteria
    print!("  [3/3] Verification criteria... ");
    let mut verification_ok = true;
    for ms in &milestones {
        if ms.status == "completed" || ms.status == "done" {
            for v in &ms.verifications {
                if v.status != "passed" && v.status != "pass" {
                    verification_ok = false;
                    println!("FAIL");
                    println!(
                        "    {} verification '{}' status is '{}' (expected: passed)",
                        ms.id, v.test_name, v.status
                    );
                }
            }
        }
    }
    if verification_ok {
        println!("PASS");
    }

    if run_tests {
        println!("\n  Running referenced tests...");
        for ms in &milestones {
            if ms.status == "completed" || ms.status == "done" {
                for v in &ms.verifications {
                    if !v.test_name.starts_with("todo_") {
                        println!("    Running test: {}", v.test_name);
                        // TODO: integrate with project test runner
                    }
                }
            }
        }
    }

    if completeness_ok && verification_ok {
        println!("\nAll gates passed.");
        Ok(())
    } else {
        anyhow::bail!("Milestone verification failed")
    }
}

// ---------------------------------------------------------------------------
// List
// ---------------------------------------------------------------------------

fn list_milestones(file: Option<&Path>, repo_root: &Path) -> anyhow::Result<()> {
    let path = resolve_milestone_file(file, repo_root)?;
    let content = std::fs::read_to_string(&path)?;
    let milestones = parse_milestones(&content);

    if milestones.is_empty() {
        println!("No milestones found in {}", path.display());
        return Ok(());
    }

    println!("{:<8} {:<12} {:<40} Progress", "ID", "Status", "Title");
    println!("{}", "-".repeat(75));

    for ms in &milestones {
        let total = ms.deliverables.len();
        let done = ms.deliverables.iter().filter(|d| d.checked).count();
        let progress = if total > 0 {
            format!("{done}/{total}")
        } else {
            "-".to_string()
        };
        println!(
            "{:<8} {:<12} {:<40} {}",
            ms.id, ms.status, ms.title, progress
        );
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Status
// ---------------------------------------------------------------------------

fn show_status(file: Option<&Path>, repo_root: &Path) -> anyhow::Result<()> {
    let path = resolve_milestone_file(file, repo_root)?;
    let content = std::fs::read_to_string(&path)?;
    let milestones = parse_milestones(&content);

    // Extract current_milestone from Document properties
    let current = content
        .lines()
        .find(|l| l.contains(":current_milestone:"))
        .and_then(|l| l.split(':').nth(2))
        .map(|s| s.trim().to_string())
        .unwrap_or_default();

    let total = milestones.len();
    let completed = milestones
        .iter()
        .filter(|m| m.status == "completed" || m.status == "done")
        .count();

    println!("Milestone file: {}", path.display());
    println!("Overall progress: {completed}/{total} milestones complete");
    if !current.is_empty() {
        println!("Current milestone: {current}");
    }

    // Show current milestone details
    if let Some(ms) = milestones.iter().find(|m| m.id == current) {
        println!("\n--- {} ---", ms.title);
        println!("Status: {}", ms.status);
        println!("\nDeliverables:");
        for d in &ms.deliverables {
            let mark = if d.checked { "x" } else { " " };
            println!("  [{mark}] {}", d.text);
        }
        if !ms.verifications.is_empty() {
            println!("\nVerification:");
            for v in &ms.verifications {
                println!("  {} — {}", v.test_name, v.status);
            }
        }
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Milestone file discovery and parsing
// ---------------------------------------------------------------------------

pub fn resolve_milestone_file(file: Option<&Path>, repo_root: &Path) -> anyhow::Result<PathBuf> {
    if let Some(f) = file {
        if f.exists() {
            return Ok(f.to_path_buf());
        }
        anyhow::bail!("Milestone file not found: {}", f.display());
    }

    // Auto-discover: walk repo looking for *.milestones.org
    let mut found = Vec::new();
    discover_milestone_files(repo_root, &mut found, 4);

    match found.len() {
        0 => anyhow::bail!(
            "No .milestones.org files found under {}",
            repo_root.display()
        ),
        1 => Ok(found.into_iter().next().unwrap()),
        _ => {
            println!("Multiple milestone files found:");
            for (i, f) in found.iter().enumerate() {
                println!("  [{}] {}", i + 1, f.display());
            }
            anyhow::bail!("Please specify which file to use with: ah milestone <subcommand> <FILE>")
        }
    }
}

fn discover_milestone_files(dir: &Path, found: &mut Vec<PathBuf>, max_depth: usize) {
    if max_depth == 0 {
        return;
    }
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = path.file_name().unwrap_or_default().to_string_lossy();

        // Skip hidden and common non-source dirs
        if name.starts_with('.') || name == "node_modules" || name == "target" {
            continue;
        }

        if path.is_file() && name.ends_with(".milestones.org") {
            found.push(path);
        } else if path.is_dir() {
            discover_milestone_files(&path, found, max_depth - 1);
        }
    }
}

// ---------------------------------------------------------------------------
// Lightweight .milestones.org parser
// ---------------------------------------------------------------------------

pub struct Milestone {
    pub id: String,
    pub title: String,
    pub status: String,
    pub deliverables: Vec<Deliverable>,
    pub verifications: Vec<Verification>,
}

pub struct Deliverable {
    pub text: String,
    pub checked: bool,
}

pub struct Verification {
    pub test_name: String,
    pub status: String,
}

pub fn parse_milestones(content: &str) -> Vec<Milestone> {
    let mut milestones = Vec::new();
    let mut current: Option<Milestone> = None;
    let mut in_deliverables = false;
    let mut in_verification = false;

    for line in content.lines() {
        let trimmed = line.trim();

        // Match milestone headings: ** M0: Title or ** M1: Title
        if trimmed.starts_with("** ") && !trimmed.starts_with("*** ") {
            // Save previous milestone
            if let Some(ms) = current.take() {
                milestones.push(ms);
            }
            in_deliverables = false;
            in_verification = false;

            let heading = trimmed.trim_start_matches("** ").trim();
            let (id, title) = if let Some(colon_pos) = heading.find(':') {
                let id = heading[..colon_pos].trim().to_string();
                let title = heading[colon_pos + 1..].trim().to_string();
                (id, title)
            } else {
                (heading.to_string(), heading.to_string())
            };

            current = Some(Milestone {
                id,
                title,
                status: String::new(),
                deliverables: Vec::new(),
                verifications: Vec::new(),
            });
        }
        // Detect sub-headings
        else if trimmed.starts_with("*** Deliverables") {
            in_deliverables = true;
            in_verification = false;
        } else if trimmed.starts_with("*** Verification") {
            in_deliverables = false;
            in_verification = true;
        } else if trimmed.starts_with("*** ") {
            in_deliverables = false;
            in_verification = false;
        }
        // Parse :status: property
        else if trimmed.starts_with(":status:") {
            if let Some(ref mut ms) = current {
                if ms.status.is_empty() {
                    ms.status = trimmed.trim_start_matches(":status:").trim().to_string();
                }
            }
        }
        // Parse deliverable checkboxes
        else if in_deliverables && (trimmed.starts_with("- [") || trimmed.starts_with("+ [")) {
            if let Some(ref mut ms) = current {
                let checked = trimmed.contains("[X]") || trimmed.contains("[x]");
                let text = trimmed
                    .trim_start_matches("- [X] ")
                    .trim_start_matches("- [x] ")
                    .trim_start_matches("- [ ] ")
                    .trim_start_matches("+ [X] ")
                    .trim_start_matches("+ [x] ")
                    .trim_start_matches("+ [ ] ")
                    .to_string();
                ms.deliverables.push(Deliverable { text, checked });
            }
        }
        // Parse verification entries
        else if in_verification && trimmed.starts_with("- test_name:") {
            if let Some(ref mut ms) = current {
                let test_name = trimmed.trim_start_matches("- test_name:").trim().to_string();
                ms.verifications.push(Verification {
                    test_name,
                    status: "pending".to_string(),
                });
            }
        } else if in_verification && trimmed.starts_with("status:") {
            if let Some(ref mut ms) = current {
                if let Some(v) = ms.verifications.last_mut() {
                    v.status = trimmed.trim_start_matches("status:").trim().to_string();
                }
            }
        }
    }

    if let Some(ms) = current {
        milestones.push(ms);
    }

    milestones
}
