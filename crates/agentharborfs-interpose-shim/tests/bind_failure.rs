// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WA3b F1: binding fails closed (`specs/CLI/snapshot.md` § `ah branch
//! exec`, "Binding fails closed"; `specs/AgentHarborFS/AgentHarborFS.md`
//! § Interpose: "A binding is never defaulted").
//!
//! A process its launcher asked to bind (`AGENTHARBORFS_BRANCH_ID`) to a
//! branch the daemon does not hold must not be served from the source or
//! from the daemon's default branch: its filesystem calls fail.
//!
//! No mocks: the real `agentharborfs-daemon` (HostFs backstore, as the
//! interpose supervisor runs it) and the real shim preloaded into `sh`. The
//! binaries are this checkout's, beside this test in its target directory
//! (`cargo build -p agentharborfs-daemon -p agentharborfs-interpose-shim`).

#![cfg(target_os = "linux")]

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// `target/<profile>/`, the directory holding the daemon and the shim.
fn target_dir() -> PathBuf {
    let exe = std::env::current_exe().expect("test executable");
    // target/<profile>/deps/<test>
    exe.parent()
        .and_then(Path::parent)
        .expect("target profile directory")
        .to_path_buf()
}

struct Daemon {
    child: Child,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        // Only the daemon this test started.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start_daemon(dir: &Path, socket: &Path, lower: &Path) -> Daemon {
    let binary = target_dir().join("agentharborfs-daemon");
    assert!(binary.exists(), "{} is not built", binary.display());
    let backstore = dir.join("backstore");
    std::fs::create_dir(&backstore).unwrap();
    let log = std::fs::File::create(dir.join("daemon.log")).unwrap();
    let child = Command::new(binary)
        .arg(socket)
        .arg("--lower-dir")
        .arg(lower)
        .args(["--backstore-mode", "HostFs", "--backstore-root"])
        .arg(&backstore)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(log))
        .spawn()
        .expect("start agentharborfs-daemon");
    let deadline = Instant::now() + Duration::from_secs(10);
    while std::os::unix::net::UnixStream::connect(socket).is_err() {
        assert!(Instant::now() < deadline, "the daemon did not listen");
        std::thread::sleep(Duration::from_millis(20));
    }
    Daemon { child }
}

/// `sh -c <script>` at `lower` with the shim preloaded and the daemon named;
/// bound to `branch` when given.
fn shimmed_sh(
    socket: &Path,
    lower: &Path,
    branch: Option<&str>,
    script: &str,
) -> std::process::Output {
    let shim = target_dir().join("libagentharborfs_interpose_shim.so");
    assert!(shim.exists(), "{} is not built", shim.display());
    let mut command = Command::new("sh");
    command
        .args(["-c", script])
        .current_dir(lower)
        .env("LD_PRELOAD", &shim)
        .env("AGENTHARBORFS_INTERPOSE_SOCKET", socket)
        .env("AGENTHARBORFS_INTERPOSE_ENABLED", "1")
        .env("AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT", lower)
        .env_remove("AGENTHARBORFS_INTERPOSE_BACKSTORE_ROOT")
        .env_remove("AGENTHARBORFS_INTERPOSE_FAIL_FAST")
        .env_remove("AGENTHARBORFS_BRANCH_ID");
    if let Some(branch) = branch {
        command.env("AGENTHARBORFS_BRANCH_ID", branch);
    }
    command.reliable_output().expect("run sh")
}

/// With `AGENTHARBORFS_BRANCH_ID` naming a branch the daemon does not hold,
/// the shimmed process's `open(O_CREAT)` in the workspace fails with `EIO`,
/// and no file appears in the source or in the default branch. Red before:
/// the shim ignored the failed bind ("Don't fail the handshake if branch
/// binding fails") and the process wrote into the daemon's default branch.
#[test]
fn f1_shim_bind_failure_fails_closed() {
    let dir = tempfile::Builder::new().prefix("wa3b-f1-bind-").tempdir().unwrap();
    let lower = dir.path().join("ws");
    std::fs::create_dir(&lower).unwrap();
    std::fs::write(lower.join("base.txt"), "baseline\n").unwrap();
    let socket = dir.path().join("agentharborfs.sock");
    let _daemon = start_daemon(dir.path(), &socket, &lower);

    let out = shimmed_sh(
        &socket,
        &lower,
        Some("ffffffffffffffff"),
        "echo x > new.txt; echo status=$?",
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stdout.contains("status=1") || !out.status.success(),
        "the create failed: stdout={stdout} stderr={stderr}"
    );
    assert!(
        stderr.contains("Input/output error"),
        "the create failed with EIO: {stderr}"
    );
    assert!(
        stderr.contains("not bound to its branch"),
        "the shim says why it failed the calls: {stderr}"
    );
    assert!(
        !lower.join("new.txt").exists(),
        "nothing was written to the source"
    );

    // The default branch: an unbound shimmed process sees it.
    let probe = shimmed_sh(
        &socket,
        &lower,
        None,
        "test -e new.txt && echo present || echo absent",
    );
    assert_eq!(
        String::from_utf8_lossy(&probe.stdout).trim(),
        "absent",
        "nothing was written to the default branch: {}",
        String::from_utf8_lossy(&probe.stderr)
    );
}
