// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(target_os = "macos")]

//! macOS file-isolation integration tests for `ah agent sandbox` with
//! the AgentFS interpose provider.
//!
//! Why this file exists
//! --------------------
//!
//! The audit underlying Windows-Interpose-Parity M6 noted Gap 4:
//! "No file-isolation assertion anywhere — even on macOS/Linux.
//!  Existing tests check 'exit code 0' but never 'host filesystem stays
//!  unchanged after the sandbox writes'."
//!
//! The macOS shim (in `crates/agentfs-interpose-shim/src/macos/`)
//! hooks the Darwin libc / syscall surface (`open`, `openat`,
//! `fcntl`, etc.) per `macOS-FS-Hooks.md`, and forwards path-level
//! opens to the AgentFS daemon over a Unix socket using `SCM_RIGHTS`.
//! This test pins the end-to-end property by:
//!
//!   1. Invoking the real `ah agent sandbox` binary as a subprocess.
//!   2. Writing a uniquely-named file FROM INSIDE the sandbox.
//!   3. Asserting the file does NOT exist on the host workspace
//!      afterwards.
//!
//! If isolation breaks (the shim mis-routes the path, the daemon FD
//! forwarding regresses, etc.) the assertion at step 3 fires
//! immediately and surfaces it as a real CLI-level regression — not a
//! mere helper-mechanics failure.
//!
//! Prerequisites
//! -------------
//!
//! The test requires an AgentFS daemon socket reachable via
//! `AH_FS_SNAPSHOTS_DAEMON_SOCKET` env var (or the platform default
//! returned by `ah_domain_types::get_default_socket_path()`, which on
//! macOS is either `/var/run/agent-harbor/ah-fs-snapshots-daemon`
//! (production) or
//! `$HOME/Library/Caches/agent-harbor/run[/{worktree-suffix}]/ah-fs-snapshots-daemon`
//! (dev mode). When neither is available the test skips with a clear
//! message rather than fail.

use std::path::PathBuf;
use std::process::Command;

/// Path to the `ah` binary the integration test should drive. Cargo
/// populates `CARGO_BIN_EXE_ah` automatically for integration tests in
/// the ah-cli crate. We never run `cargo build` from inside a test —
/// the binaries are built ahead-of-time by `just build-rust-test-binaries`.
fn ah_binary_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

/// Resolve an AgentFS daemon socket path, or `None` when the daemon
/// isn't available — the test skips in that case.
fn resolve_agentfs_socket_path() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("AH_FS_SNAPSHOTS_DAEMON_SOCKET") {
        if !p.is_empty() {
            let candidate = PathBuf::from(p);
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }
    let default = ah_domain_types::get_default_socket_path();
    if default.exists() {
        return Some(default);
    }
    None
}

/// Create a fresh git repo in a temp dir and return it.
fn fresh_git_workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let status = Command::new("git")
        .args(["init", "--quiet"])
        .current_dir(dir.path())
        .status()
        .expect("git init");
    assert!(status.success(), "git init failed");
    let _ = Command::new("git")
        .args(["config", "user.email", "ah-test@example.invalid"])
        .current_dir(dir.path())
        .status();
    let _ = Command::new("git")
        .args(["config", "user.name", "ah-test"])
        .current_dir(dir.path())
        .status();
    dir
}

/// Run `ah agent sandbox --fs-snapshots <provider> -- bash -c '<cmd>'`
/// and return (exit_code, stdout, stderr). Inherits the daemon-socket
/// env var.
fn run_sandbox(
    ah: &std::path::Path,
    cwd: &std::path::Path,
    provider: &str,
    bash_cmd: &str,
    socket_path: &std::path::Path,
) -> (i32, String, String) {
    let output = Command::new(ah)
        .args([
            "agent",
            "sandbox",
            "--fs-snapshots",
            provider,
            "--",
            "bash",
            "-c",
            bash_cmd,
        ])
        .env("AH_FS_SNAPSHOTS_DAEMON_SOCKET", socket_path)
        .current_dir(cwd)
        .output()
        .expect("ah agent sandbox spawn");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// The core file-isolation assertion. Mirrors the Windows variant in
/// `sandbox_workspace_agentfs_windows.rs::assert_sandbox_does_not_leak`.
fn assert_sandbox_does_not_leak(provider: &str) {
    let Some(socket_path) = resolve_agentfs_socket_path() else {
        eprintln!(
            "[skip] AgentFS daemon socket not available — set \
             AH_FS_SNAPSHOTS_DAEMON_SOCKET or start the daemon at \
             the macOS default location \
             (/var/run/agent-harbor/ah-fs-snapshots-daemon in production, \
             $HOME/Library/Caches/agent-harbor/run/... in dev mode) \
             before running this test."
        );
        return;
    };

    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();

    let marker = format!(
        "_leak_check_{}_{}.txt",
        provider.replace('-', "_"),
        std::process::id()
    );
    let bash_cmd = format!("touch '{marker}'");

    let (rc, stdout, stderr) =
        run_sandbox(&ah, ws_path, provider, &bash_cmd, &socket_path);

    assert_eq!(
        rc, 0,
        "ah agent sandbox --fs-snapshots {provider} exited non-zero ({rc}).\n\
         stdout:\n{stdout}\n\
         stderr:\n{stderr}",
    );

    let leaked = ws_path.join(&marker);
    assert!(
        !leaked.exists(),
        "ISOLATION VIOLATION: `{marker}` written inside the sandbox \
         (provider = {provider}) leaked to the host workspace at \
         {}. This means the AgentFS interpose shim did NOT intercept \
         the write — the macOS shim's libc/syscall hooks have \
         regressed or the daemon FD-forwarding flow is broken.\n\
         stderr:\n{stderr}",
        leaked.display()
    );
}

/// macOS-side regression detector for the AgentFS interpose mode.
/// Asserts that `ah agent sandbox --fs-snapshots agentfs-interpose --
/// bash -c 'touch <marker>'` does NOT leave `<marker>` on the host
/// workspace.
///
/// The macOS shim should already be hooking the relevant libc/syscall
/// surface and daemon-forwarding the open, so this test is expected
/// to pass on a healthy macOS build. If it fails, it surfaces a
/// previously-hidden macOS-shim bug — do NOT add `#[ignore]` or
/// weaken the assertion; investigate the failure.
#[test]
fn macos_sandbox_agentfs_interpose_does_not_leak_writes() {
    assert_sandbox_does_not_leak("agentfs-interpose");
}
