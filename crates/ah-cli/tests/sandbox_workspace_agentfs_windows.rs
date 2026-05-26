// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(target_os = "windows")]

//! Windows file-isolation integration tests for `ah agent sandbox` with
//! the AgentFS provider.
//!
//! Why this file exists
//! --------------------
//!
//! Prior to 2026-05, the entire Windows-sandbox e2e suite at
//! `crates/ah-sandbox-windows-e2e-tests/tests/*.rs` exercised Detours-based
//! DLL injection using a test-only helper `inject::launch_with_dll()`.
//! That helper bypassed the real `ah agent sandbox` CLI path. Meanwhile
//! the production `ah-cli/src/sandbox.rs` Windows branch was calling
//! `ah_sandbox_windows::run_in_job_object()` — a function explicitly
//! documented to NOT inject any DLL ("DLL injection is intentionally
//! NOT used here..."). As a result, every `ah agent sandbox --fs-snapshots
//! agentfs-interpose` invocation spawned an un-hooked bash that wrote
//! straight to host NTFS, and the test suite passed because no test
//! exercised the actual CLI path with a real file-isolation assertion.
//!
//! The fix wires DLL injection through a new
//! `run_in_job_object_with_dlls` entry point and the CLI now passes
//! the AgentFS interpose shim into it. These tests pin that behavior
//! by:
//!   1. Invoking the real `ah agent sandbox` binary as a subprocess.
//!   2. Writing a uniquely-named file FROM INSIDE the sandbox.
//!   3. Asserting the file does NOT exist on the host workspace afterwards.
//!
//! If isolation breaks again (the DLL fails to inject, the shim
//! mis-routes the path, the Job-Object spawn regresses to plain
//! CreateProcessW, etc.) the assertion at step 3 fires immediately and
//! identifies the test as a real-world CLI-level regression — not a
//! mere unit-test failure on a code path users don't exercise.
//!
//! Prerequisites
//! -------------
//!
//! Both tests require an existing AgentFS WinFsp mount whose control
//! file is reachable via the `AGENTFS_CONTROL_PATH` env var (or the
//! default mount point from `ah-domain-types::get_default_mount_point()`).
//! When neither is available the tests skip with a clear message
//! rather than fail — the AgentFS daemon is part of the host
//! environment, not something this crate's tests can stand up
//! on their own.

use std::path::PathBuf;
use std::process::Command;

/// Locate the `ah.exe` binary built by `cargo build`. Prefers release.
fn find_ah_binary() -> PathBuf {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let target_root = std::path::Path::new(manifest_dir).join("..").join("..").join("target");
    for profile in ["release", "debug"] {
        let candidate = target_root.join(profile).join("ah.exe");
        if candidate.exists() {
            return candidate;
        }
    }
    panic!(
        "ah.exe not found under {}; build with `cargo build --release -p ah-cli`",
        target_root.display()
    );
}

/// Resolve an AgentFS WinFsp control endpoint, or `None` when no mount
/// is available — the tests skip in that case.
fn resolve_agentfs_control_path() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("AGENTFS_CONTROL_PATH") {
        let candidate = PathBuf::from(p);
        if candidate.exists() {
            return Some(candidate);
        }
    }
    let default = ah_domain_types::get_default_mount_point().join(".agentfs").join("control");
    if default.exists() {
        return Some(default);
    }
    None
}

/// Create a fresh git repo in a temp dir and return its absolute path.
/// The bench-style integrity check uses `git status --porcelain --ignored`
/// to detect leakage, so the workspace must be a real git repo.
fn fresh_git_workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let status = Command::new("git")
        .args(["init", "--quiet"])
        .current_dir(dir.path())
        .status()
        .expect("git init");
    assert!(status.success(), "git init failed");
    // git requires user.email/name for any commit-y operations; we don't
    // commit but newer git on Windows still warns. Set repo-local
    // identity to keep the noise down.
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

/// Run `ah agent sandbox --fs-snapshots <provider> -- bash -c '<cmd>'` and
/// return (exit_code, stdout, stderr). Inherits `AGENTFS_CONTROL_PATH`.
fn run_sandbox(
    ah: &std::path::Path,
    cwd: &std::path::Path,
    provider: &str,
    bash_cmd: &str,
    control_path: &std::path::Path,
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
        .env("AGENTFS_CONTROL_PATH", control_path)
        .current_dir(cwd)
        .output()
        .expect("ah agent sandbox spawn");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// The core file-isolation assertion. Lives outside the individual
/// test fns so both `agentfs` and `agentfs-interpose` exercise the
/// same shape and any future provider variant can drop in trivially.
fn assert_sandbox_does_not_leak(provider: &str) {
    let Some(control_path) = resolve_agentfs_control_path() else {
        eprintln!(
            "[skip] AgentFS WinFsp mount not available — set AGENTFS_CONTROL_PATH \
             or start `agentfs-winfsp-host Z:` before running this test."
        );
        return;
    };

    let ah = find_ah_binary();
    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();

    // Marker filename embeds the provider + a randomish suffix so
    // failures across providers don't share a smoking gun.
    let marker = format!(
        "_leak_check_{}_{}.txt",
        provider.replace('-', "_"),
        std::process::id()
    );
    let bash_cmd = format!("touch '{marker}'");

    let (rc, stdout, stderr) =
        run_sandbox(&ah, ws_path, provider, &bash_cmd, &control_path);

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
         the write — either the DLL failed to inject, the shim \
         mis-routed the path, or the sandbox spawn regressed to a \
         non-injecting CreateProcess variant.\n\
         stderr:\n{stderr}",
        leaked.display()
    );
}

/// `--fs-snapshots agentfs-interpose` must NOT leak writes to the host.
#[test]
fn windows_sandbox_agentfs_interpose_does_not_leak_writes() {
    assert_sandbox_does_not_leak("agentfs-interpose");
}

/// `--fs-snapshots agentfs` (auto-pick the platform mode — Fuse/WinFsp
/// on Windows) must also not leak writes. The Detours injection happens
/// at process-spawn time and is orthogonal to which AgentFS mode the
/// provider selected — both modes need the shim loaded into the child.
#[test]
fn windows_sandbox_agentfs_auto_does_not_leak_writes() {
    assert_sandbox_does_not_leak("agentfs");
}
