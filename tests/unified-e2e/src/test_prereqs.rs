// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared prerequisite helpers for unified E2E tests.

use anyhow::{Context, Result, bail};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

fn executable_name(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

/// Return the repository root from the unified-e2e crate location.
pub fn repo_root() -> Result<PathBuf> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .with_context(|| {
            format!(
                "failed to derive repository root from {}",
                manifest_dir.display()
            )
        })
}

/// Find or build a workspace binary required by the unified E2E tests.
pub fn ensure_workspace_binary(package: &str, binary: &str, env_var: &str) -> Result<PathBuf> {
    if let Some(path) = std::env::var_os(env_var) {
        let path = PathBuf::from(path);
        if path.exists() {
            return Ok(path);
        }
        bail!("{} points to a missing path: {}", env_var, path.display());
    }

    let root = repo_root()?;
    let debug_bin = root.join("target").join("debug").join(executable_name(binary));
    if debug_bin.exists() {
        return Ok(debug_bin);
    }

    if let Ok(path) = which::which(binary) {
        return Ok(path);
    }

    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"));
    let output = Command::new(cargo)
        .args(["build", "-p", package, "--bin", binary])
        .current_dir(&root)
        .output()
        .with_context(|| format!("failed to run cargo build for {binary}"))?;

    if !output.status.success() {
        bail!(
            "cargo build -p {package} --bin {binary} failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    if !debug_bin.exists() {
        bail!(
            "cargo build completed but {binary} was not found at {}",
            debug_bin.display()
        );
    }

    Ok(debug_bin)
}

/// Find or build the local mock-agent binary required by the unified E2E tests.
pub fn ensure_mock_agent_binary() -> Result<PathBuf> {
    ensure_workspace_binary("mock-agent", "mock-agent", "AH_MOCK_AGENT_BINARY")
}

/// Find the built loop-driver CLI script required by the unified E2E tests.
pub fn find_loop_driver_script() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("AH_LOOP_DRIVER_SCRIPT") {
        let path = PathBuf::from(path);
        if path.exists() {
            return Ok(path);
        }
        bail!(
            "AH_LOOP_DRIVER_SCRIPT points to a missing path: {}",
            path.display()
        );
    }

    let candidate = repo_root()?.join("packages/loop-driver/dist/cli.js");
    if candidate.exists() {
        return Ok(candidate);
    }

    bail!(
        "loop-driver CLI script not found at {}; build it with just build-loop-driver",
        candidate.display()
    )
}

fn run_git(dir: &Path, args: &[&str]) -> Result<std::process::Output> {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .with_context(|| format!("failed to run git {:?} in {}", args, dir.display()))?;

    if !output.status.success() {
        bail!(
            "git {:?} failed in {}\nstdout:\n{}\nstderr:\n{}",
            args,
            dir.display(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    Ok(output)
}

/// Initialize a git repository with a real initial commit.
pub fn init_git_repo_with_initial_commit(dir: &Path, message: &str) -> Result<()> {
    run_git(dir, &["init", "--initial-branch", "main"])?;
    run_git(dir, &["add", "."])?;

    let staged_status = Command::new("git")
        .args(["diff", "--cached", "--quiet"])
        .current_dir(dir)
        .status()
        .with_context(|| format!("failed to inspect staged changes in {}", dir.display()))?;

    match staged_status.code() {
        Some(0) => {
            let seed_path = dir.join("agent-harbor-test-workspace.txt");
            std::fs::write(&seed_path, "initial test workspace\n").with_context(|| {
                format!("failed to write git seed file {}", seed_path.display())
            })?;
            run_git(dir, &["add", "agent-harbor-test-workspace.txt"])?;
        }
        Some(1) => {}
        _ => {
            bail!(
                "git diff --cached --quiet failed in {} with status {}",
                dir.display(),
                staged_status
            );
        }
    }

    run_git(
        dir,
        &[
            "-c",
            "user.email=test@e2e.test",
            "-c",
            "user.name=E2E Test",
            "commit",
            "-m",
            message,
        ],
    )?;

    Ok(())
}
