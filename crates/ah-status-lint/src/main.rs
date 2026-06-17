// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Milestone file linter for Agent Harbor `.milestones.org` files (also
//! handles legacy `.status.org` and `.plan.org` files).
//!
//! This tool validates milestone files according to the specification in
//! `specs/Public/Milestones-Files.md`. It checks:
//!
//! - Property syntax (must use :PROPERTIES: blocks, not #+PROPERTY:)
//! - Document structure (required sections: Document, Introduction, Milestones)
//! - Milestone structure (required subsections: Deliverables, Verification)
//! - Property values (valid dates, status values, etc.)
//! - Test verification (file paths exist, test names exist in files)
//! - Path validation (Key Source Files paths exist)
//!
//! # Usage
//!
//! ```bash
//! # Lint specific files
//! ah-status-lint specs/Public/ACP-Gaps.status.org
//!
//! # Lint all status files in a directory
//! ah-status-lint --all specs/Public/
//!
//! # Check only (don't verify test existence)
//! ah-status-lint --skip-test-check specs/Public/ACP-Gaps.status.org
//! ```

mod parser;
mod rules;

use anyhow::{Context, Result};
use clap::Parser;
use colored::Colorize;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

use parser::StatusFile;
use rules::{LintError, LintResult, LintWarning};

#[derive(Parser, Debug)]
#[command(name = "ah-status-lint")]
#[command(about = "Lint Agent Harbor status.org files")]
#[command(version)]
struct Args {
    /// Files to lint (or directories if --all is specified)
    #[arg(required = true)]
    paths: Vec<PathBuf>,

    /// Recursively find and lint all .status.org files
    #[arg(long)]
    all: bool,

    /// Skip test existence checks (faster, but less thorough)
    #[arg(long)]
    skip_test_check: bool,

    /// Skip file path existence checks
    #[arg(long)]
    skip_path_check: bool,

    /// Output format: text (default), json
    #[arg(long, default_value = "text")]
    format: String,
}

fn main() -> Result<()> {
    let args = Args::parse();

    let files = collect_files(&args.paths, args.all)?;

    if files.is_empty() {
        eprintln!("{}", "No .status.org files found".yellow());
        return Ok(());
    }

    let mut total_errors = 0;
    let mut total_warnings = 0;

    for file_path in &files {
        let result = lint_file(file_path, &args)?;

        if args.format == "text" {
            print_result(file_path, &result);
        }

        total_errors += result.errors.len();
        total_warnings += result.warnings.len();
    }

    // Print summary
    if args.format == "text" {
        println!();
        if total_errors == 0 && total_warnings == 0 {
            println!(
                "{} {} file(s) checked, no issues found",
                "✓".green(),
                files.len()
            );
        } else {
            println!(
                "{} error(s), {} warning(s) in {} file(s)",
                total_errors.to_string().red(),
                total_warnings.to_string().yellow(),
                files.len()
            );
        }
    }

    if total_errors > 0 {
        std::process::exit(1);
    }

    Ok(())
}

/// Whether the path is an AH-specific structured file the linter handles:
/// `.status.org` (legacy), `.milestones.org`, or `.plan.org`. The milestone
/// rename (commit 7f9093e9) moved active files to `.milestones.org`; the
/// pre-commit `milestone-lint` hook passes those, so they must be accepted
/// here or the linter silently validates nothing.
fn is_ah_lint_file(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "org")
        && path.file_name().is_some_and(|n| {
            let n = n.to_string_lossy();
            n.contains(".status.") || n.contains(".milestones.") || n.contains(".plan.")
        })
}

/// Collect all files to lint based on arguments.
fn collect_files(paths: &[PathBuf], recursive: bool) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();

    for path in paths {
        if path.is_file() {
            if is_ah_lint_file(path) {
                files.push(path.clone());
            } else {
                eprintln!(
                    "{}: {} is not a .milestones.org / .plan.org / .status.org file",
                    "Warning".yellow(),
                    path.display()
                );
            }
        } else if path.is_dir() {
            if recursive {
                for entry in
                    WalkDir::new(path).follow_links(true).into_iter().filter_map(|e| e.ok())
                {
                    let p = entry.path();
                    if p.is_file() && is_ah_lint_file(p) {
                        files.push(p.to_path_buf());
                    }
                }
            } else {
                eprintln!(
                    "{}: {} is a directory, use --all to recursively lint",
                    "Warning".yellow(),
                    path.display()
                );
            }
        } else {
            eprintln!("{}: {} does not exist", "Error".red(), path.display());
        }
    }

    Ok(files)
}

/// Lint a single status file.
fn lint_file(path: &PathBuf, args: &Args) -> Result<LintResult> {
    let content = std::fs::read_to_string(path)
        .with_context(|| format!("Failed to read {}", path.display()))?;

    let status_file = StatusFile::parse(&content, path)?;

    let result = rules::lint(
        &status_file,
        path,
        !args.skip_test_check,
        !args.skip_path_check,
    );

    Ok(result)
}

/// Print lint results for a file.
fn print_result(path: &Path, result: &LintResult) {
    if result.errors.is_empty() && result.warnings.is_empty() {
        println!("{} {}", "✓".green(), path.display());
        return;
    }

    println!("\n{}:", path.display().to_string().bold());

    for error in &result.errors {
        print_error(error);
    }

    for warning in &result.warnings {
        print_warning(warning);
    }
}

fn print_error(error: &LintError) {
    let line_info = error.line.map(|l| format!(":{}", l)).unwrap_or_default();
    println!(
        "  {} {}{}: {}",
        "[ERROR]".red().bold(),
        "Line".dimmed(),
        line_info.dimmed(),
        error.message
    );
}

fn print_warning(warning: &LintWarning) {
    let line_info = warning.line.map(|l| format!(":{}", l)).unwrap_or_default();
    println!(
        "  {} {}{}: {}",
        "[WARN]".yellow().bold(),
        "Line".dimmed(),
        line_info.dimmed(),
        warning.message
    );
}
