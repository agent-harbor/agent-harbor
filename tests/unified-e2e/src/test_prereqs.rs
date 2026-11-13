// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared prerequisite helpers for unified E2E tests.

use ah_process_output::ReliableOutput;
use anyhow::{Context, Result, bail, ensure};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

fn executable_name(name: &str) -> String {
    ah_test_paths::executable_file_name(name)
}

/// Locate a pre-built workspace binary.
///
/// Delegates to `ah-test-paths`, which honors `CARGO_TARGET_DIR`. Getting this
/// right matters beyond correctness: when the fast path misses, the callers
/// below shell out to `cargo build`, and a nested build blocks on the Cargo
/// package-cache lock already held by the outer `cargo nextest` run — the
/// suite then hangs rather than failing.
fn prebuilt_binary(binary: &str) -> Option<PathBuf> {
    ah_test_paths::find_executable(binary)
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
    if let Some(path) = prebuilt_binary(binary) {
        return Ok(path);
    }

    if let Ok(path) = which::which(binary) {
        return Ok(path);
    }

    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"));
    let output = Command::new(cargo)
        .args(["build", "-p", package, "--bin", binary])
        .current_dir(&root)
        .reliable_output()
        .with_context(|| format!("failed to run cargo build for {binary}"))?;

    if !output.status.success() {
        bail!(
            "cargo build -p {package} --bin {binary} failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    prebuilt_binary(binary).with_context(|| {
        format!(
            "cargo build completed but {binary} was not found under {}",
            ah_test_paths::target_dir().display()
        )
    })
}

/// Find or build a local workspace binary required by the unified E2E tests.
///
/// Unlike [`ensure_workspace_binary`], this never falls back to a binary from
/// `PATH`: callers use it when subprocesses must exercise the just-built
/// workspace binary rather than a user-installed command.
pub fn ensure_local_workspace_binary(
    package: &str,
    binary: &str,
    env_var: &str,
) -> Result<PathBuf> {
    if let Some(path) = std::env::var_os(env_var) {
        let path = PathBuf::from(path);
        if path.exists() {
            return Ok(path);
        }
        bail!("{} points to a missing path: {}", env_var, path.display());
    }

    let root = repo_root()?;
    if let Some(path) = prebuilt_binary(binary) {
        return Ok(path);
    }

    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"));
    let output = Command::new(cargo)
        .args(["build", "-p", package, "--bin", binary])
        .current_dir(&root)
        .reliable_output()
        .with_context(|| format!("failed to run cargo build for {binary}"))?;

    if !output.status.success() {
        bail!(
            "cargo build -p {package} --bin {binary} failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    prebuilt_binary(binary).with_context(|| {
        format!(
            "cargo build completed but {binary} was not found under {}",
            ah_test_paths::target_dir().display()
        )
    })
}

/// Find or build the local `ah` CLI binary required by unified E2E subprocesses.
pub fn ensure_ah_binary() -> Result<PathBuf> {
    ensure_local_workspace_binary("ah-cli", "ah", "AH_BIN")
}

/// Find or build the local mock-agent binary required by the unified E2E tests.
pub fn ensure_mock_agent_binary() -> Result<PathBuf> {
    ensure_workspace_binary("mock-agent", "mock-agent", "AH_MOCK_AGENT_BINARY")
}

/// Configure process-wide binary discovery so subprocesses use the local `ah`.
///
/// The REST task handler and nested `agent record` launches call
/// `ah_core::agent_executor::ah_full_path()` from inside integration-test
/// binaries. `AH_BIN` makes that resolution explicit, and prepending the parent
/// directory keeps shell-based child processes on the same binary.
pub fn configure_ah_binary_for_e2e(ah_binary: &Path) -> Result<PathBuf> {
    let canonical = std::fs::canonicalize(ah_binary)
        .with_context(|| format!("failed to canonicalize ah binary {}", ah_binary.display()))?;

    let expected_name = executable_name("ah");
    ensure!(
        canonical.file_name().and_then(|name| name.to_str()) == Some(expected_name.as_str()),
        "configured ah binary has unexpected file name: {}",
        canonical.display()
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let mode = std::fs::metadata(&canonical)
            .with_context(|| format!("failed to stat ah binary {}", canonical.display()))?
            .permissions()
            .mode();
        ensure!(
            mode & 0o111 != 0,
            "configured ah binary is not executable: {}",
            canonical.display()
        );
    }

    let bin_dir = canonical
        .parent()
        .with_context(|| format!("ah binary has no parent directory: {}", canonical.display()))?;

    let mut path_entries = vec![bin_dir.to_path_buf()];
    if let Some(current_path) = std::env::var_os("PATH") {
        path_entries.extend(std::env::split_paths(&current_path).filter(|entry| entry != bin_dir));
    }
    let joined_path = std::env::join_paths(path_entries).context("failed to build PATH")?;

    std::env::set_var("AH_BIN", &canonical);
    std::env::set_var("PATH", joined_path);

    Ok(canonical)
}

/// Ensure and configure the local `ah` binary for unified E2E tests.
pub fn ensure_ah_binary_for_e2e() -> Result<PathBuf> {
    let ah_binary = ensure_ah_binary()?;
    configure_ah_binary_for_e2e(&ah_binary)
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
        .reliable_output()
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

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use super::*;
    #[cfg(unix)]
    use std::sync::Mutex;

    // Only consumed by the `#[cfg(unix)]` test below (unix `PermissionsExt`
    // required to make an executable script).
    #[cfg(unix)]
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[cfg(unix)]
    struct RestoreEnv {
        key: &'static str,
        value: Option<OsString>,
    }

    #[cfg(unix)]
    impl RestoreEnv {
        fn capture(key: &'static str) -> Self {
            Self {
                key,
                value: std::env::var_os(key),
            }
        }
    }

    #[cfg(unix)]
    impl Drop for RestoreEnv {
        fn drop(&mut self) {
            if let Some(value) = &self.value {
                std::env::set_var(self.key, value);
            } else {
                std::env::remove_var(self.key);
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn configure_ah_binary_for_e2e_sets_ah_bin_and_path_for_core_resolution() {
        use std::os::unix::fs::PermissionsExt;

        let _env_lock = ENV_LOCK.lock().expect("env lock");
        let _ah_bin = RestoreEnv::capture("AH_BIN");
        let _path = RestoreEnv::capture("PATH");

        let temp = tempfile::TempDir::new().expect("create tempdir");
        let bin_dir = temp.path().join("target").join("debug");
        std::fs::create_dir_all(&bin_dir).expect("create bin dir");
        let ah_binary = bin_dir.join("ah");
        std::fs::write(&ah_binary, b"#!/bin/sh\nexit 0\n").expect("write fake ah");
        let mut permissions = std::fs::metadata(&ah_binary).expect("stat fake ah").permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&ah_binary, permissions).expect("chmod fake ah");

        let other_path = temp.path().join("other-bin");
        std::fs::create_dir_all(&other_path).expect("create other path");
        std::env::set_var(
            "PATH",
            std::env::join_paths([&other_path]).expect("join PATH"),
        );

        let configured =
            configure_ah_binary_for_e2e(&ah_binary).expect("configure ah binary for tests");

        assert_eq!(
            std::env::var_os("AH_BIN").as_deref(),
            Some(configured.as_os_str())
        );
        let path_entries: Vec<_> =
            std::env::split_paths(&std::env::var_os("PATH").expect("PATH should be configured"))
                .collect();
        assert_eq!(
            path_entries.first().map(PathBuf::as_path),
            configured.parent(),
            "local ah directory must be first in PATH"
        );

        let resolved = ah_core::agent_executor::ah_full_path().expect("resolve ah path");
        assert_eq!(
            PathBuf::from(resolved),
            configured,
            "ah_full_path must honor AH_BIN instead of falling back to the test binary"
        );
    }
}
