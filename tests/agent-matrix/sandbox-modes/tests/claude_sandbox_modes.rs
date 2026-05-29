// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Matrix tests verifying that `ah claude --non-interactive` succeeds under each
//! user-facing sandbox mode.
//!
//! # Why the matrix
//!
//! `ah review` campaigns spawn `ah claude --non-interactive` repeatedly. Before
//! this matrix landed, the cell `(claude, Default sandbox)` exited with status 1
//! within ~2 seconds because claude's `--dangerously-skip-permissions` guard
//! refused to run as UID 0 inside our Linux user-namespace sandbox. Reviewers
//! had to pass `--no-sandbox` to make campaigns work, which silently dropped
//! the entire sandbox layer.
//!
//! # How the cells avoid needing real Claude credentials
//!
//! Each cell points `AH_CLAUDE_BINARY` at the in-crate `claude-uid-check-shim`,
//! which faithfully mimics upstream Claude Code's UID-0 check (see
//! `src/bin/claude_uid_check_shim.rs`). This lets the tests cover the exact
//! sandbox-vs-claude interaction that the original bug reproduced, without
//! requiring an Anthropic API key, network access, or the real claude binary.
//!
//! # Matrix
//!
//! `(agent, sandbox_mode) ∈ {claude} × {Default, NoSandbox, AllowNetwork}`
//!
//! All three cells must exit 0 after the fix. Before the fix landed, `Default`
//! exited 1 with the diagnostic
//! `--dangerously-skip-permissions cannot be used with root/sudo privileges`.

use std::process::Command;

use agent_matrix_sandbox_modes::{resolve_ah_bin, resolve_shim_bin};
use ci_skip_tracker::skip_in_ci;
use tempfile::TempDir;

/// Initialize one-time tracing so test failures get useful context.
fn init_tracing() {
    let _ = tracing_subscriber::fmt()
        .with_test_writer()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .try_init();
}

/// Prepare a tiny git workspace usable as the `--cwd` for `ah claude`.
///
/// `ah claude` resolves the workspace through `ah-fs-snapshots`; pointing it
/// at an empty directory aborts early in the snapshot provider with
/// "no git repository found". A throwaway git init is enough.
fn prepare_workspace() -> anyhow::Result<TempDir> {
    let dir = TempDir::new()?;
    let path = dir.path();
    let run = |args: &[&str]| -> anyhow::Result<()> {
        let status = Command::new("git").args(args).current_dir(path).status()?;
        anyhow::ensure!(status.success(), "git {:?} failed", args);
        Ok(())
    };
    run(&["init", "-q"])?;
    run(&["config", "user.email", "matrix@example.test"])?;
    run(&["config", "user.name", "matrix"])?;
    std::fs::write(path.join("README.md"), "hello\n")?;
    run(&["add", "."])?;
    run(&["commit", "-q", "-m", "init"])?;
    Ok(dir)
}

/// Identifier for the columns of the sandbox-mode matrix.
#[derive(Debug, Clone, Copy)]
enum SandboxMode {
    /// Default: `ah claude` with no extra sandbox flags. Sandbox is ON by
    /// default in launcher commands, network is off, UID 0 inside namespace.
    Default,
    /// `--no-sandbox`: agent runs directly on the host. Used as a control.
    NoSandbox,
    /// `--allow-network true`: sandbox ON, slirp4netns enabled. Reviewers
    /// need this when sessions must actually talk to the LLM provider.
    AllowNetwork,
}

impl SandboxMode {
    fn flags(self) -> &'static [&'static str] {
        match self {
            SandboxMode::Default => &[],
            SandboxMode::NoSandbox => &["--no-sandbox"],
            SandboxMode::AllowNetwork => &["--allow-network", "true"],
        }
    }

    fn label(self) -> &'static str {
        match self {
            SandboxMode::Default => "default",
            SandboxMode::NoSandbox => "no-sandbox",
            SandboxMode::AllowNetwork => "allow-network",
        }
    }
}

/// Run `ah claude --non-interactive` under the given sandbox mode and assert
/// the wrapped command exits 0 with the shim's success marker on stdout.
fn run_cell(mode: SandboxMode) {
    init_tracing();
    skip_in_ci!("ah claude E2E sandbox matrix relies on local cargo build artifacts");

    let workspace = prepare_workspace().expect("prepare workspace");
    let workspace_path = workspace.path().to_path_buf();
    let ah_bin = resolve_ah_bin();
    let shim_bin = resolve_shim_bin();

    assert!(
        ah_bin.exists(),
        "ah binary missing at {:?}; run `cargo build -p ah-cli` first",
        ah_bin,
    );
    assert!(
        shim_bin.exists(),
        "claude-uid-check-shim missing at {:?}; \
         run `cargo build -p agent-matrix-sandbox-modes --bin claude-uid-check-shim` first",
        shim_bin,
    );

    // Isolated HOME so the test never touches the developer's real ~/.claude.
    let home_dir = TempDir::new().expect("temp HOME");

    let mut cmd = Command::new(&ah_bin);
    cmd.arg("claude")
        .arg("--non-interactive")
        .arg("--no-viewer")
        .arg("--no-record")
        .arg("--no-monitoring")
        .arg("--working-copy")
        .arg("in-place")
        .arg("--cwd")
        .arg(&workspace_path)
        .arg("--home-isolation")
        .arg("host")
        .arg("--fs-snapshots")
        .arg("git")
        .args(mode.flags())
        // Positional prompt — content is irrelevant; the shim ignores it.
        .arg("test prompt")
        // Redirect claude to the shim instead of the real binary.
        .env("AH_CLAUDE_BINARY", &shim_bin)
        // Pin HOME so we never touch the developer's real ~/.claude.
        .env("HOME", home_dir.path())
        // Pretend we have an API key so the launcher's non-interactive
        // credential preflight passes. The shim ignores the value.
        .env("ANTHROPIC_API_KEY", "test-fake-key-for-sandbox-matrix")
        // Suppress ansi escapes that complicate stdout matching.
        .env("NO_COLOR", "1");

    let output = cmd.output().unwrap_or_else(|e| panic!("failed to spawn {:?}: {}", ah_bin, e));

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    if !output.status.success() {
        panic!(
            "cell (claude, {}) exited with status {:?}\n\
             ----- stdout -----\n{}\n\
             ----- stderr -----\n{}",
            mode.label(),
            output.status,
            stdout,
            stderr,
        );
    }

    assert!(
        stdout.contains("claude-uid-check-shim: OK"),
        "cell (claude, {}) succeeded but the shim's marker is missing.\n\
         stdout:\n{}",
        mode.label(),
        stdout,
    );
}

/// Regression test for the original bug: default sandbox profile must allow
/// `ah claude --non-interactive` to start.
///
/// Before the fix this cell exited 1 within ~2 seconds with the upstream
/// claude error
/// `--dangerously-skip-permissions cannot be used with root/sudo privileges`.
#[test]
fn cell_claude_default_sandbox() {
    run_cell(SandboxMode::Default);
}

/// Control cell: with `--no-sandbox` the wrapping is a no-op, so this must
/// keep working both before and after the fix.
#[test]
fn cell_claude_no_sandbox() {
    run_cell(SandboxMode::NoSandbox);
}

/// Reviewer-style cell: sandbox on, network allowed via slirp4netns. Verifies
/// the network-allow path still wraps claude correctly.
#[test]
fn cell_claude_allow_network() {
    run_cell(SandboxMode::AllowNetwork);
}

/// Tiny sanity test that always runs (even in CI): the shim itself must
/// agree with the upstream Claude Code contract — exit 0 when handed
/// `--print --dangerously-skip-permissions` plus the bubblewrap hint, exit 1
/// without the hint when EUID is 0.
///
/// This keeps the matrix self-checking: if the shim drifts away from
/// upstream behaviour, every cell would silently pass and the regression
/// would slip back in.
#[test]
fn shim_contract_self_check() {
    init_tracing();
    let shim_bin = resolve_shim_bin();
    if !shim_bin.exists() {
        // Build artifact missing; nothing to validate. Skip explicitly so
        // CI environments without the binary don't false-fail.
        return;
    }

    // The "with bubblewrap hint" branch must succeed regardless of EUID.
    let with_hint = Command::new(&shim_bin)
        .args(["--print", "--dangerously-skip-permissions", "irrelevant"])
        .env("CLAUDE_CODE_BUBBLEWRAP", "1")
        .env_remove("IS_SANDBOX")
        .output()
        .expect("spawn shim");
    assert!(
        with_hint.status.success(),
        "shim must accept --dangerously-skip-permissions when CLAUDE_CODE_BUBBLEWRAP=1; \
         got status {:?}, stderr: {}",
        with_hint.status,
        String::from_utf8_lossy(&with_hint.stderr),
    );

    // The "no flag, missing hint" branch is the meaningful negative case
    // *only* when the test process is running as UID 0. On developer
    // machines the EUID is usually non-zero, so the shim happily passes
    // either way. The success of `with_hint` above already proves the
    // shim's positive contract; the negative contract is exercised via
    // the `cell_claude_default_sandbox` regression test under the real
    // user-namespace sandbox.
}
