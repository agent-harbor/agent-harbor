// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(target_os = "linux")]

//! Linux file-isolation integration tests for `ah agent sandbox` with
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
//! The Unix shim (in `crates/agentfs-interpose-shim/src/linux/`) hooks
//! the POSIX libc / direct-syscall surface and forwards path-level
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
//! The test uses an AgentFS daemon socket reachable via
//! `AH_FS_SNAPSHOTS_DAEMON_SOCKET` env var or the platform default returned by
//! `ah_domain_types::get_default_socket_path()`. If that socket is absent or
//! stale, the test starts a local `ah-fs-snapshots-daemon` and keeps it alive
//! until the isolation assertion finishes.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Path to the `ah` binary the integration test should drive. Cargo
/// populates `CARGO_BIN_EXE_ah` automatically for integration tests in
/// the ah-cli crate. We never run `cargo build` from inside a test —
/// the binaries are built ahead-of-time by `just build-rust-test-binaries`.
fn ah_binary_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

/// Resolve an AgentFS daemon socket path. If the configured/default daemon
/// socket is absent or stale, start a test-owned daemon for the duration of
/// the test so the isolation assertion always exercises the real interpose
/// path.
///
/// Resolution order (matches `DaemonClient::new` in
/// `crates/ah-fs-snapshots-daemon/src/client.rs`):
///   1. `AH_FS_SNAPSHOTS_DAEMON_SOCKET` env var (if set & non-empty).
///   2. `ah_domain_types::get_default_socket_path()` — the
///      platform-derived default, which on Linux is
///      `$XDG_RUNTIME_DIR/agentfsd[/{worktree-suffix}]/ah-fs-snapshots-daemon`.
fn ensure_agentfs_daemon() -> AgentfsDaemonGuard {
    if let Ok(p) = std::env::var("AH_FS_SNAPSHOTS_DAEMON_SOCKET") {
        if !p.is_empty() {
            let candidate = PathBuf::from(p);
            if daemon_socket_responds(&candidate) {
                return AgentfsDaemonGuard::existing(candidate);
            }
            return AgentfsDaemonGuard::start(candidate);
        }
    }
    AgentfsDaemonGuard::start(test_agentfs_socket_path())
}

struct AgentfsDaemonGuard {
    socket_path: PathBuf,
    child: Option<Child>,
    log_dir: Option<PathBuf>,
}

impl AgentfsDaemonGuard {
    fn existing(socket_path: PathBuf) -> Self {
        Self {
            socket_path,
            child: None,
            log_dir: None,
        }
    }

    fn start(socket_path: PathBuf) -> Self {
        let daemon = sibling_target_binary("ah-fs-snapshots-daemon");
        assert!(
            daemon.exists(),
            "ah-fs-snapshots-daemon binary not found at {}",
            daemon.display()
        );

        if let Some(parent) = socket_path.parent() {
            std::fs::create_dir_all(parent).expect("create AgentFS daemon socket dir");
        }
        if socket_path.exists() {
            std::fs::remove_file(&socket_path).expect("remove stale AgentFS daemon socket");
        }
        for sidecar in [
            socket_path.with_extension("pid"),
            socket_path.with_extension("unit"),
        ] {
            if sidecar.exists() {
                std::fs::remove_file(&sidecar).unwrap_or_else(|err| {
                    panic!(
                        "remove stale AgentFS daemon sidecar {}: {err}",
                        sidecar.display()
                    )
                });
            }
        }

        let log_dir = socket_path.parent().unwrap_or_else(|| Path::new("/tmp")).join(format!(
            "sandbox-workspace-agentfs-linux-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&log_dir).expect("create AgentFS daemon log dir");
        let log_path = log_dir.join("sandbox-workspace-agentfs-linux.log");
        let stdout = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .expect("open AgentFS daemon log");
        let stderr = stdout.try_clone().expect("clone AgentFS daemon log");

        let mut child = Command::new(&daemon)
            .arg("--socket-path")
            .arg(&socket_path)
            .arg("--log-level")
            .arg("warn")
            .arg("--log-dir")
            .arg(&log_dir)
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(stderr)
            .spawn()
            .unwrap_or_else(|err| {
                panic!(
                    "failed to start ah-fs-snapshots-daemon at {}: {err}",
                    daemon.display()
                )
            });

        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if daemon_socket_responds(&socket_path) {
                return Self {
                    socket_path,
                    child: Some(child),
                    log_dir: Some(log_dir),
                };
            }
            if let Some(status) = child.try_wait().expect("poll AgentFS daemon child") {
                panic!(
                    "ah-fs-snapshots-daemon exited before accepting connections ({status}); log: {}",
                    log_path.display()
                );
            }
            std::thread::sleep(Duration::from_millis(100));
        }

        let _ = child.kill();
        let _ = child.wait();
        panic!(
            "ah-fs-snapshots-daemon did not accept connections at {} within 10s; log: {}",
            socket_path.display(),
            log_path.display()
        );
    }

    fn socket_path(&self) -> &Path {
        &self.socket_path
    }
}

impl Drop for AgentfsDaemonGuard {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_file(&self.socket_path);
            let _ = std::fs::remove_file(self.socket_path.with_extension("pid"));
            let _ = std::fs::remove_file(self.socket_path.with_extension("unit"));
        }
        if let Some(log_dir) = &self.log_dir {
            let _ = std::fs::remove_dir_all(log_dir);
        }
    }
}

fn daemon_socket_responds(socket_path: &Path) -> bool {
    socket_path.exists()
        && Command::new(sibling_target_binary("ah-fs-snapshots-daemonctl"))
            .arg("--socket-path")
            .arg(socket_path)
            .arg("ping")
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
}

fn sibling_target_binary(name: &str) -> PathBuf {
    ah_binary_path()
        .parent()
        .expect("ah binary should have a target dir")
        .join(name)
}

fn test_agentfs_socket_path() -> PathBuf {
    PathBuf::from("/tmp").join(format!("ah-afs-sandbox-{}.sock", std::process::id()))
}

fn test_interpose_runtime_dir() -> PathBuf {
    PathBuf::from("/tmp").join(format!("ah-afs-interpose-{}", std::process::id()))
}

/// Create a fresh git repo in a temp dir and return it. The
/// bench-style integrity check uses `git status --porcelain --ignored`
/// to detect leakage, so the workspace must be a real git repo.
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
    let interpose_runtime = test_interpose_runtime_dir();
    let interpose_socket = interpose_runtime.join("agentfs.sock");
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
        .env("AGENTFS_INTERPOSE_RUNTIME_DIR_HINT", &interpose_runtime)
        .env("AGENTFS_INTERPOSE_SOCKET_HINT", &interpose_socket)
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
    let daemon = ensure_agentfs_daemon();

    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();

    let marker = format!(
        "_leak_check_{}_{}.txt",
        provider.replace('-', "_"),
        std::process::id()
    );
    let invocation_leak = std::env::current_dir().expect("test current dir").join(&marker);
    let _ = std::fs::remove_file(&invocation_leak);
    let _ = std::fs::remove_dir_all(test_interpose_runtime_dir());
    let bash_cmd = format!("touch '{marker}'");

    let (rc, stdout, stderr) = run_sandbox(&ah, ws_path, provider, &bash_cmd, daemon.socket_path());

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
         the write — the Unix shim's libc / syscall hooks have \
         regressed or the daemon FD-forwarding flow is broken.\n\
         stderr:\n{stderr}",
        leaked.display()
    );
    assert!(
        !invocation_leak.exists(),
        "ISOLATION VIOLATION: `{marker}` written inside the sandbox \
         (provider = {provider}) leaked to the test process cwd at \
         {}. This indicates the sandbox reused stale AgentFS interpose \
         state for a different repository or failed to honor the requested \
         working directory.\n\
         stderr:\n{stderr}",
        invocation_leak.display()
    );
    let _ = std::fs::remove_dir_all(test_interpose_runtime_dir());
}

/// Linux-side regression detector for the AgentFS interpose mode.
/// Asserts that `ah agent sandbox --fs-snapshots agentfs-interpose --
/// bash -c 'touch <marker>'` does NOT leave `<marker>` on the host
/// workspace.
///
/// The Unix shim should already be hooking the relevant libc/syscall
/// surface and daemon-forwarding the open, so this test is expected
/// to pass on a healthy Linux build. If it fails, it surfaces a
/// previously-hidden Unix-shim bug — do NOT add `#[ignore]` or weaken
/// the assertion; investigate the failure.
#[test]
fn linux_sandbox_agentfs_interpose_does_not_leak_writes() {
    assert_sandbox_does_not_leak("agentfs-interpose");
}
