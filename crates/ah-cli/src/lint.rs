// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout

//! `ah lint` — Unified linting for AH-specific file formats.

use clap::Args;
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
    let files = if args.files.is_empty() {
        discover_lintable_files(repo_root)
    } else {
        args.files.clone()
    };

    if files.is_empty() {
        println!("No lintable files found.");
        return Ok(());
    }

    println!("Linting {} file(s)...", files.len());

    // Build args for ah-status-lint
    let mut cmd_args: Vec<String> = Vec::new();
    if !args.check_tests {
        cmd_args.push("--skip-test-check".to_string());
    }
    cmd_args.push("--skip-path-check".to_string());

    match &args.format {
        LintOutputFormat::Json => {
            cmd_args.push("--format".to_string());
            cmd_args.push("json".to_string());
        }
        LintOutputFormat::Text => {}
    }

    // The existing linter requires --all when passing directories
    // We always pass individual files, so just append them
    for file in &files {
        cmd_args.push(file.to_string_lossy().to_string());
    }

    // Try to find the linter binary
    let linter = find_linter_binary(repo_root)?;

    let status = if linter.file_name().and_then(|name| name.to_str()) == Some("cargo") {
        std::process::Command::new(&linter)
            .current_dir(repo_root)
            .args(["run", "-q", "-p", "ah-status-lint", "--"])
            .args(&cmd_args)
            .status()?
    } else {
        std::process::Command::new(&linter)
            .current_dir(repo_root)
            .args(&cmd_args)
            .status()?
    };

    if !status.success() {
        anyhow::bail!(
            "Linting failed with exit code: {}",
            status.code().unwrap_or(-1)
        );
    }

    Ok(())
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

fn find_linter_binary(repo_root: &Path) -> anyhow::Result<PathBuf> {
    for var in &[
        "CARGO_BIN_EXE_ah-status-lint",
        "CARGO_BIN_EXE_ah_status_lint",
    ] {
        if let Ok(path) = std::env::var(var) {
            let path = PathBuf::from(path);
            if path.exists() {
                return Ok(path);
            }
        }
    }

    // Try ah-status-lint (current name) or ah-milestone-lint (future name)
    for name in &["ah-status-lint", "ah-milestone-lint"] {
        if let Ok(path) = which::which(name) {
            return Ok(path);
        }
    }

    for dir in linter_search_dirs(repo_root) {
        for name in linter_binary_names() {
            let path = dir.join(name);
            if path.exists() {
                return Ok(path);
            }
        }
    }

    if Path::new("crates/ah-status-lint/Cargo.toml").exists() {
        return Ok(PathBuf::from("cargo"));
    }

    anyhow::bail!("Linter binary not found. Build it with: cargo build -p ah-status-lint")
}

fn linter_search_dirs(repo_root: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();

    if let Ok(current_exe) = std::env::current_exe() {
        if let Some(dir) = current_exe.parent() {
            dirs.push(dir.to_path_buf());
        }
    }

    dirs.push(repo_root.join("target/debug"));
    dirs.push(repo_root.join("target/release"));
    dirs.push(PathBuf::from("target/debug"));
    dirs.push(PathBuf::from("target/release"));
    dirs
}

fn linter_binary_names() -> &'static [&'static str] {
    if cfg!(windows) {
        &[
            "ah-status-lint.exe",
            "ah-milestone-lint.exe",
            "ah-status-lint",
            "ah-milestone-lint",
        ]
    } else {
        &["ah-status-lint", "ah-milestone-lint"]
    }
}
