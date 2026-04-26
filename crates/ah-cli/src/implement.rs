// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout

//! `ah implement` -- Run the implementation loop for a milestones plan.
//!
//! Reads a `.milestones.org` file, identifies pending milestones, and (in
//! dry-run mode) shows the execution plan.  The real agent execution loop is
//! stubbed for now.

use std::path::{Path, PathBuf};

use clap::Args;

use crate::milestone::{self, Milestone};

/// Implement milestones from a plan file
#[derive(Args, Clone)]
pub struct ImplementArgs {
    /// Milestones to implement (e.g., "M1", "M3-M5", or omit for all pending)
    #[arg()]
    pub milestones: Option<String>,

    /// Path to milestones file (auto-discovers if omitted)
    #[arg(short, long, default_value = "plan.milestones.org")]
    pub file: PathBuf,

    /// Agent to use for implementation
    #[arg(long, default_value = "claude")]
    pub agent: String,

    /// Model override
    #[arg(long)]
    pub model: Option<String>,

    /// Run in dry-run mode (show plan without executing)
    #[arg(long)]
    pub dry_run: bool,

    /// Run ah review after each milestone
    #[arg(long, default_value = "true")]
    pub review: bool,

    /// Non-interactive mode
    #[arg(long)]
    pub non_interactive: bool,
}

impl ImplementArgs {
    pub async fn run(self, repo_root: &Path) -> anyhow::Result<()> {
        // 1. Resolve and read the milestones file
        let path = resolve_file(&self.file, repo_root)?;
        let content = std::fs::read_to_string(&path)?;
        let all_milestones = milestone::parse_milestones(&content);

        if all_milestones.is_empty() {
            anyhow::bail!("No milestones found in {}", path.display());
        }

        // 2. Determine which milestones to run
        let selected = select_milestones(&all_milestones, self.milestones.as_deref())?;

        if selected.is_empty() {
            println!("No pending milestones to implement.");
            return Ok(());
        }

        // 3. Dry-run: show the execution plan
        if self.dry_run {
            return print_dry_run(&selected, &path, &self.agent, self.model.as_deref());
        }

        // 4. Real execution (skeleton)
        println!(
            "Implementing {} milestone(s) from {}\n",
            selected.len(),
            path.display()
        );

        for ms in &selected {
            println!("--- {} : {} ---", ms.id, ms.title);
            println!("  Status: {} -> in_progress", ms.status);

            let prompt = build_agent_prompt(ms);
            println!("  Agent: {}", self.agent);
            if let Some(ref model) = self.model {
                println!("  Model: {model}");
            }
            println!();
            // TODO: Update status to in_progress in the milestones file
            // TODO: Launch agent via AgentStartArgs pattern
            println!(
                "  [stub] Would launch agent with prompt ({} chars)",
                prompt.len()
            );
            // TODO: Wait for agent completion
            if self.review {
                println!("  [stub] Would run `ah review` for milestone {}", ms.id);
            }
            // TODO: Update status to completed in the milestones file
            println!();
        }

        println!("Implementation loop complete (stub -- no agents were launched).");
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// File resolution
// ---------------------------------------------------------------------------

/// Resolve the milestones file path.
///
/// If the explicit path exists, use it.  Otherwise fall back to the
/// auto-discovery logic from `milestone::resolve_milestone_file`.
fn resolve_file(file: &Path, repo_root: &Path) -> anyhow::Result<PathBuf> {
    if file.exists() {
        return Ok(file.to_path_buf());
    }
    // Fall back to auto-discovery
    milestone::resolve_milestone_file(None, repo_root)
}

// ---------------------------------------------------------------------------
// Milestone selection
// ---------------------------------------------------------------------------

/// Parse a milestone selector string and return the matching milestones (by
/// reference into the parsed list).
///
/// Supports:
///   - `None`  -> all milestones with status `pending` or `in_progress`
///   - `"M3"`  -> just milestone M3
///   - `"M3-M5"` -> milestones M3, M4, M5
fn select_milestones<'a>(
    milestones: &'a [Milestone],
    selector: Option<&str>,
) -> anyhow::Result<Vec<&'a Milestone>> {
    match selector {
        None => {
            // All pending / in_progress milestones
            Ok(milestones
                .iter()
                .filter(|m| {
                    m.status == "pending"
                        || m.status == "in_progress"
                        || m.status == "planned"
                        || m.status.is_empty()
                })
                .collect())
        }
        Some(sel) => {
            if let Some((start_str, end_str)) = sel.split_once('-') {
                // Range: M3-M5
                let start = parse_milestone_number(start_str)?;
                let end = parse_milestone_number(end_str)?;
                if end < start {
                    anyhow::bail!("Invalid range: {sel} (end < start)");
                }
                let mut result = Vec::new();
                for num in start..=end {
                    let id = format!("M{num}");
                    if let Some(ms) = milestones.iter().find(|m| m.id == id) {
                        result.push(ms);
                    } else {
                        anyhow::bail!("Milestone {id} not found in file");
                    }
                }
                Ok(result)
            } else {
                // Single milestone: M3
                let id = sel.to_string();
                let ms = milestones
                    .iter()
                    .find(|m| m.id == id)
                    .ok_or_else(|| anyhow::anyhow!("Milestone {id} not found in file"))?;
                Ok(vec![ms])
            }
        }
    }
}

/// Extract the numeric part from a milestone identifier like "M3".
fn parse_milestone_number(s: &str) -> anyhow::Result<u32> {
    let digits = s.trim_start_matches('M').trim_start_matches('m');
    digits
        .parse::<u32>()
        .map_err(|_| anyhow::anyhow!("Invalid milestone identifier: {s} (expected M<number>)"))
}

// ---------------------------------------------------------------------------
// Dry-run output
// ---------------------------------------------------------------------------

fn print_dry_run(
    milestones: &[&Milestone],
    file: &Path,
    agent: &str,
    model: Option<&str>,
) -> anyhow::Result<()> {
    println!("=== Dry Run: Implementation Plan ===\n");
    println!("Milestones file: {}", file.display());
    println!("Agent: {agent}");
    if let Some(m) = model {
        println!("Model: {m}");
    }
    println!("Milestones to implement: {}\n", milestones.len());

    for (i, ms) in milestones.iter().enumerate() {
        println!("--- Step {} of {} ---", i + 1, milestones.len());
        println!("Milestone: {} — {}", ms.id, ms.title);
        println!(
            "Current status: {}",
            if ms.status.is_empty() {
                "(none)"
            } else {
                &ms.status
            }
        );

        if !ms.deliverables.is_empty() {
            println!("\nDeliverables:");
            for d in &ms.deliverables {
                let mark = if d.checked { "x" } else { " " };
                println!("  [{mark}] {}", d.text);
            }
        }

        if !ms.verifications.is_empty() {
            println!("\nVerification:");
            for v in &ms.verifications {
                println!("  - {} (status: {})", v.test_name, v.status);
            }
        }

        println!("\nAgent prompt that would be sent:");
        println!("  ----");
        let prompt = build_agent_prompt(ms);
        for line in prompt.lines() {
            println!("  {line}");
        }
        println!("  ----");
        println!();
    }

    println!("=== End of dry run (no agents were launched) ===");
    Ok(())
}

// ---------------------------------------------------------------------------
// Prompt construction
// ---------------------------------------------------------------------------

/// Build the implementation prompt for a single milestone.
fn build_agent_prompt(ms: &Milestone) -> String {
    let mut prompt = format!(
        "Implement milestone {id}: {title}\n\n",
        id = ms.id,
        title = ms.title,
    );

    if !ms.deliverables.is_empty() {
        prompt.push_str("## Deliverables\n\n");
        for d in &ms.deliverables {
            let mark = if d.checked { "x" } else { " " };
            prompt.push_str(&format!("- [{mark}] {}\n", d.text));
        }
        prompt.push('\n');
    }

    if !ms.verifications.is_empty() {
        prompt.push_str("## Verification Criteria\n\n");
        for v in &ms.verifications {
            prompt.push_str(&format!("- {}: {}\n", v.test_name, v.status));
        }
        prompt.push('\n');
    }

    prompt.push_str(
        "Please implement all deliverables listed above. \
         After implementation, verify that all verification criteria pass.\n",
    );

    prompt
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::milestone::parse_milestones;

    const SAMPLE_ORG: &str = r#"#+TITLE: Test Milestones

* Document
  :PROPERTIES:
  :status: active
  :current_milestone: M1
  :END:

* Milestones

** M0: Bootstrap project
   :PROPERTIES:
   :status: completed
   :END:

*** Deliverables
    - [x] Set up repository
    - [x] Add CI configuration

*** Verification
    - test_name: test_bootstrap
      status: passed

** M1: Add core feature
   :PROPERTIES:
   :status: in_progress
   :END:

*** Deliverables
    - [ ] Implement parser
    - [ ] Add tests

*** Verification
    - test_name: test_parser
      status: pending

** M2: Polish and docs
   :PROPERTIES:
   :status: pending
   :END:

*** Deliverables
    - [ ] Write documentation
    - [ ] Add examples

*** Verification
    - test_name: test_docs
      status: pending

** M3: Release
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [ ] Prepare changelog
"#;

    #[test]
    fn select_all_pending() {
        let milestones = parse_milestones(SAMPLE_ORG);
        let selected = select_milestones(&milestones, None).unwrap();
        // M1 (in_progress), M2 (pending), M3 (planned)
        assert_eq!(selected.len(), 3);
        assert_eq!(selected[0].id, "M1");
        assert_eq!(selected[1].id, "M2");
        assert_eq!(selected[2].id, "M3");
    }

    #[test]
    fn select_single() {
        let milestones = parse_milestones(SAMPLE_ORG);
        let selected = select_milestones(&milestones, Some("M2")).unwrap();
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].id, "M2");
    }

    #[test]
    fn select_range() {
        let milestones = parse_milestones(SAMPLE_ORG);
        let selected = select_milestones(&milestones, Some("M1-M3")).unwrap();
        assert_eq!(selected.len(), 3);
        assert_eq!(selected[0].id, "M1");
        assert_eq!(selected[1].id, "M2");
        assert_eq!(selected[2].id, "M3");
    }

    #[test]
    fn select_missing_milestone_errors() {
        let milestones = parse_milestones(SAMPLE_ORG);
        assert!(select_milestones(&milestones, Some("M99")).is_err());
    }

    #[test]
    fn select_invalid_range_errors() {
        let milestones = parse_milestones(SAMPLE_ORG);
        assert!(select_milestones(&milestones, Some("M3-M1")).is_err());
    }

    #[test]
    fn build_prompt_contains_deliverables() {
        let milestones = parse_milestones(SAMPLE_ORG);
        let ms = milestones.iter().find(|m| m.id == "M1").unwrap();
        let prompt = build_agent_prompt(ms);
        assert!(prompt.contains("Implement milestone M1"));
        assert!(prompt.contains("Implement parser"));
        assert!(prompt.contains("Add tests"));
        assert!(prompt.contains("test_parser"));
    }

    #[test]
    fn parse_milestone_number_valid() {
        assert_eq!(parse_milestone_number("M3").unwrap(), 3);
        assert_eq!(parse_milestone_number("M0").unwrap(), 0);
        assert_eq!(parse_milestone_number("M12").unwrap(), 12);
    }

    #[test]
    fn parse_milestone_number_invalid() {
        assert!(parse_milestone_number("Mfoo").is_err());
        assert!(parse_milestone_number("").is_err());
    }
}
