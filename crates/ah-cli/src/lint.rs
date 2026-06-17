// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout

//! `ah lint` — Unified linting for AH-specific file formats.
//!
//! The milestone-file linter runs in-process here. It validates milestone
//! files according to the specification in `specs/Public/Milestones-Files.md`
//! (also applied to legacy `.status.org` and `.plan.org` files). It checks:
//!
//! - Property syntax (must use :PROPERTIES: blocks, not #+PROPERTY:)
//! - Document structure (required sections: Document, Introduction, Milestones)
//! - Milestone structure (required subsections: Deliverables, Verification)
//! - Property values (valid dates, status values, etc.)
//! - Test verification (file paths exist, test names exist in files)
//! - Path validation (Key Source Files paths exist)

mod parser;
mod rules;

use clap::Args;
use colored::Colorize;
use parser::StatusFile;
use rules::{LintError, LintResult, LintWarning};
use std::path::{Path, PathBuf};

#[derive(Args)]
pub struct LintArgs {
    /// Files to lint (if empty, discovers all AH files in the project)
    pub files: Vec<PathBuf>,

    /// Auto-fix issues where possible
    #[arg(long)]
    pub fix: bool,

    /// Only validate test name references (milestone files)
    #[arg(long)]
    pub check_tests: bool,

    /// Output format
    #[arg(long, value_enum, default_value = "text")]
    pub format: LintOutputFormat,
}

#[derive(Clone, clap::ValueEnum)]
pub enum LintOutputFormat {
    Text,
    Json,
}

pub async fn run(args: &LintArgs, repo_root: &Path) -> anyhow::Result<()> {
    let _ = args.fix; // auto-fix is not implemented; flag accepted for compatibility

    let files = if args.files.is_empty() {
        discover_lintable_files(repo_root)
    } else {
        // Explicit arguments may be files or directories. Directories are
        // expanded by discovering all AH lint files beneath them.
        let mut expanded = Vec::new();
        for path in &args.files {
            if path.is_dir() {
                discover_recursive(path, &mut expanded);
            } else {
                expanded.push(path.clone());
            }
        }
        expanded.sort();
        expanded
    };

    // Only keep AH-specific structured files; warn about anything else.
    let files = collect_files(&files);

    if files.is_empty() {
        match &args.format {
            LintOutputFormat::Text => {
                eprintln!("{}", "No .milestones.org files found".yellow());
            }
            LintOutputFormat::Json => {}
        }
        return Ok(());
    }

    // Default behavior (no --check-tests) matches the old linter run with
    // `--skip-test-check --skip-path-check`: structure/vocabulary only.
    let check_tests = args.check_tests;
    let check_paths = false;

    let mut total_errors = 0;
    let mut total_warnings = 0;

    for file_path in &files {
        let result = lint_file(file_path, check_tests, check_paths)?;

        if let LintOutputFormat::Text = &args.format {
            print_result(file_path, &result);
        }

        total_errors += result.errors.len();
        total_warnings += result.warnings.len();
    }

    if let LintOutputFormat::Text = &args.format {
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
        anyhow::bail!("Linting failed: {} error(s) found", total_errors);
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

/// Filter the candidate paths down to the AH-specific structured files,
/// warning about any file that is not a `.milestones.org` / `.plan.org` /
/// `.status.org` file.
fn collect_files(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for path in paths {
        if is_ah_lint_file(path) {
            files.push(path.clone());
        } else {
            eprintln!(
                "{}: {} is not a .milestones.org / .plan.org / .status.org file",
                "Warning".yellow(),
                path.display()
            );
        }
    }
    files
}

/// Lint a single milestone/status file in-process.
fn lint_file(path: &Path, check_tests: bool, check_paths: bool) -> anyhow::Result<LintResult> {
    let content = std::fs::read_to_string(path)
        .map_err(|e| anyhow::anyhow!("Failed to read {}: {}", path.display(), e))?;

    let status_file = StatusFile::parse(&content, path)?;

    let result = rules::lint(&status_file, path, check_tests, check_paths);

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

fn discover_lintable_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    discover_recursive(root, &mut files);
    files.sort();
    files
}

fn discover_recursive(dir: &Path, files: &mut Vec<PathBuf>) {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };

    for entry in entries.flatten() {
        let path = entry.path();
        let name = path.file_name().unwrap_or_default().to_string_lossy();

        // Skip common non-spec directories
        if path.is_dir() {
            if !["node_modules", "target", ".git", ".yarn", "vendor"].contains(&name.as_ref()) {
                discover_recursive(&path, files);
            }
            continue;
        }

        // Collect .milestones.org, .status.org, and .plan.org files
        let name_str = name.to_string();
        if name_str.ends_with(".milestones.org")
            || name_str.ends_with(".status.org")
            || name_str.ends_with(".plan.org")
        {
            files.push(path);
        }
    }
}
