// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout

//! `ah lint` — Unified linting for AH-specific file formats.
//!
//! The milestone-file linter runs in-process here. It validates milestone
//! files according to the specification in `specs/Milestones-Files.md`
//! (also applied to legacy `.status.org` and `.plan.org` files). It checks:
//!
//! - Property syntax (must use :PROPERTIES: blocks, not #+PROPERTY:)
//! - Document structure (inline plans and milestone wiki roots/detail pages)
//! - Milestone structure (required subsections: Deliverables, Verification)
//! - Property values (valid dates, status values, etc.)
//! - Test verification (file paths exist, test names exist in files)
//! - Path validation (Key Source Files paths exist)

mod parser;
mod rules;
pub mod status_gate;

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

    /// Additionally verify that every non-pending verification pointer
    /// resolves to a real test (milestone files). Opt-in: the pre-commit hook
    /// runs plain `ah lint` and checks structure/vocabulary only.
    #[arg(long)]
    pub check_tests: bool,

    /// Additionally verify that every Key Source Files path exists
    /// (milestone files). Opt-in for the same reason as `--check-tests`.
    #[arg(long)]
    pub check_paths: bool,

    /// Run the evidence-derived milestone status gate: fail the build when a
    /// milestone whose `:status:` is `completed` has any linked verification
    /// test that is not `passing`. This is the CI status-gate deliverable
    /// (Durable-Execution-State-and-HA M8); status must be evidence-derived,
    /// not a hand-set label. Combinable with the ordinary structure lint.
    #[arg(long)]
    pub status_gate: bool,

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

    // Test-existence and path checking are both opt-in, per
    // `specs/Milestones-Files.md` §"Test Name Validation" /
    // §"Path Validation": plain `ah lint` (what the pre-commit hook runs)
    // validates structure and vocabulary only. `check_paths` used to be
    // hard-wired to `false`, which made `check_file_paths` unreachable from
    // the CLI; `--check-paths` is the flag the spec names for it.
    let check_tests = args.check_tests;
    let check_paths = args.check_paths;

    let mut total_errors = 0;
    let mut total_warnings = 0;

    // The structural lint (sections/properties/vocabulary/test-existence) is
    // the default. `--status-gate` is a FOCUSED check that runs ONLY the
    // evidence-derived status gate, so a CI gate job reports exactly the
    // completed-but-failing violations without being conflated with unrelated
    // structural debt. The two checks are still composable: run `ah lint`
    // (structure) and `ah lint --status-gate` (status) as separate steps.
    if !args.status_gate {
        for file_path in &files {
            let result = lint_file(file_path, check_tests, check_paths)?;

            if let LintOutputFormat::Text = &args.format {
                print_result(file_path, &result);
            }

            total_errors += result.errors.len();
            total_warnings += result.warnings.len();
        }
    }

    // Evidence-derived status gate (M8 deliverable): a milestone may only
    // claim `:status: completed` when every linked verification test is
    // passing. Each violation counts as a hard error.
    if args.status_gate {
        for file_path in &files {
            // The gate only judges milestone files; `.plan.org` / `.status.org`
            // are still parsed by the same tree, so the section walk is a no-op
            // for files without a `* Milestones` section.
            let violations = status_gate::check_path(file_path)?;
            for v in &violations {
                if let LintOutputFormat::Text = &args.format {
                    println!("\n{}:", file_path.display().to_string().bold());
                    println!(
                        "  {} {}:{}: milestone '{}' is :status: completed but verification test '{}' is '{}' (not passing); status must be evidence-derived",
                        "[STATUS-GATE]".red().bold(),
                        "Line".dimmed(),
                        v.test_line,
                        v.milestone_title,
                        v.test_name,
                        v.test_status,
                    );
                }
            }
            total_errors += violations.len();
        }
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

/// The pre-commit `milestone-lint` hook's verdict on one file, as error
/// messages. An empty vector means the hook would accept the file.
///
/// This reproduces exactly what the hook runs — plain `ah lint <file>`, i.e.
/// `--check-tests` and `--check-paths` OFF — because the hook's gate is that
/// command's exit code, and `run` above exits non-zero on errors only
/// (warnings are informational). Callers that need the stricter modes should
/// invoke `run` with the corresponding `LintArgs`.
///
/// Exposed so the repository can assert properties of its own lint
/// configuration in-process rather than by shelling out to a built `ah`
/// binary; see `crates/ah-cli/tests/milestone_lint_exclude_list.rs`, which
/// holds `.pre-commit-config.yaml`'s `milestone-lint` exclude list to the set
/// of files that genuinely fail. Returns only the messages, not the internal
/// diagnostic types, so the rule structs stay private.
pub fn plain_lint_errors(path: &Path) -> anyhow::Result<Vec<String>> {
    let result = lint_file(path, false, false)?;
    Ok(result
        .errors
        .into_iter()
        .map(|error| match error.line {
            Some(line) => format!("line {}: {}", line, error.message),
            None => error.message,
        })
        .collect())
}

/// Every dangling Key Source Files citation in one milestone file, as error
/// messages. An empty vector means every cited path exists.
///
/// This is `ah lint --check-paths`'s findings *and nothing else*: the
/// structural rules are deliberately excluded so a gate on dangling citations
/// cannot be reddened by unrelated structural debt, and — the direction that
/// actually bites — cannot be quietly greened by a caller filtering message
/// text. Conflating the modes is the mistake
/// `crates/ah-cli/tests/milestone_lint_exclude_list.rs` documents at length for
/// `--check-tests`; the same applies here.
///
/// Exposed so the repository can audit its own milestone files in-process,
/// without a built `ah` binary; see
/// `crates/ah-cli/tests/milestone_key_source_paths.rs`.
pub fn key_source_path_errors(path: &Path) -> anyhow::Result<Vec<String>> {
    let content = std::fs::read_to_string(path)
        .map_err(|e| anyhow::anyhow!("Failed to read {}: {}", path.display(), e))?;
    let status_file = StatusFile::parse(&content, path)?;

    Ok(rules::key_source_paths_only(&status_file, path)
        .errors
        .into_iter()
        .map(|error| match error.line {
            Some(line) => format!("line {}: {}", line, error.message),
            None => error.message,
        })
        .collect())
}

/// Every Key Source Files path cited by one milestone file, in document order.
///
/// The companion to [`key_source_path_errors`]: a gate that only ever asserts
/// "no errors" passes just as happily when nothing was parsed at all, which is
/// exactly how a broken extractor hides. Callers use this to assert the audit
/// actually read the entries it claims to have checked.
pub fn key_source_paths(path: &Path) -> anyhow::Result<Vec<String>> {
    let content = std::fs::read_to_string(path)
        .map_err(|e| anyhow::anyhow!("Failed to read {}: {}", path.display(), e))?;
    let status_file = StatusFile::parse(&content, path)?;

    let mut paths = Vec::new();
    let Some(milestones) = status_file
        .find_section("Milestones")
        .or_else(|| status_file.find_section("Milestone Content"))
    else {
        return Ok(paths);
    };
    for milestone in &milestones.subsections {
        for section in milestone.subsections.iter().filter(|s| s.title == "Key Source Files") {
            paths.extend(section.file_paths.iter().map(|entry| entry.path.clone()));
        }
    }
    Ok(paths)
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
