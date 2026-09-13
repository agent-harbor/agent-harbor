// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(target_os = "linux")]

//! Linux file-isolation integration tests for `ah agent sandbox` with
//! the AgentHarborFS interpose provider.
//!
//! Why this file exists
//! --------------------
//!
//! The audit underlying Windows-Interpose-Parity M6 noted Gap 4:
//! "No file-isolation assertion anywhere — even on macOS/Linux.
//!  Existing tests check 'exit code 0' but never 'host filesystem stays
//!  unchanged after the sandbox writes'."
//!
//! The Unix shim (in `crates/agentharborfs-interpose-shim/src/linux/`) hooks
//! the POSIX libc / direct-syscall surface and forwards path-level
//! opens to the AgentHarborFS daemon over a Unix socket using `SCM_RIGHTS`.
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
//! The test uses an AgentHarborFS daemon socket reachable via
//! `AH_FS_SNAPSHOTS_DAEMON_SOCKET` env var or the platform default returned by
//! `ah_domain_types::get_default_socket_path()`. If that socket is absent or
//! stale, the test starts a local `ah-fs-snapshots-daemon` and keeps it alive
//! until the isolation assertion finishes.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Path to the `ah` binary the integration test should drive. Cargo
/// populates `CARGO_BIN_EXE_ah` automatically for integration tests in
/// the ah-cli crate. We never run `cargo build` from inside a test —
/// the binaries are built ahead-of-time by `just build-rust-test-binaries`.
fn ah_binary_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

/// Resolve an AgentHarborFS daemon socket path. If the configured/default daemon
/// socket is absent or stale, start a test-owned daemon for the duration of
/// the test so the isolation assertion always exercises the real interpose
/// path.
///
/// Resolution order (matches `DaemonClient::new` in
/// `crates/ah-fs-snapshots-daemon/src/client.rs`):
///   1. `AH_FS_SNAPSHOTS_DAEMON_SOCKET` env var (if set & non-empty).
///   2. `ah_domain_types::get_default_socket_path()` — the
///      platform-derived default, which on Linux is
///      `$XDG_RUNTIME_DIR/agentharborfsd[/{worktree-suffix}]/ah-fs-snapshots-daemon`.
fn ensure_agentharborfs_daemon() -> AgentHarborFsDaemonGuard {
    if let Ok(p) = std::env::var("AH_FS_SNAPSHOTS_DAEMON_SOCKET") {
        if !p.is_empty() {
            let candidate = PathBuf::from(p);
            if daemon_socket_responds(&candidate) {
                return AgentHarborFsDaemonGuard::existing(candidate);
            }
            return AgentHarborFsDaemonGuard::start(candidate);
        }
    }
    AgentHarborFsDaemonGuard::start(test_agentharborfs_socket_path())
}

struct AgentHarborFsDaemonGuard {
    socket_path: PathBuf,
    child: Option<Child>,
    log_dir: Option<PathBuf>,
}

impl AgentHarborFsDaemonGuard {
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
            std::fs::create_dir_all(parent).expect("create AgentHarborFS daemon socket dir");
        }
        if socket_path.exists() {
            std::fs::remove_file(&socket_path).expect("remove stale AgentHarborFS daemon socket");
        }
        for sidecar in [
            socket_path.with_extension("pid"),
            socket_path.with_extension("unit"),
        ] {
            if sidecar.exists() {
                std::fs::remove_file(&sidecar).unwrap_or_else(|err| {
                    panic!(
                        "remove stale AgentHarborFS daemon sidecar {}: {err}",
                        sidecar.display()
                    )
                });
            }
        }

        let log_dir = socket_path.parent().unwrap_or_else(|| Path::new("/tmp")).join(format!(
            "sandbox-workspace-agentharborfs-linux-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&log_dir).expect("create AgentHarborFS daemon log dir");
        let log_path = log_dir.join("sandbox-workspace-agentharborfs-linux.log");
        let stdout = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .expect("open AgentHarborFS daemon log");
        let stderr = stdout.try_clone().expect("clone AgentHarborFS daemon log");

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
            if let Some(status) = child.try_wait().expect("poll AgentHarborFS daemon child") {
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

impl Drop for AgentHarborFsDaemonGuard {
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

fn test_agentharborfs_socket_path() -> PathBuf {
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
    let interpose_socket = interpose_runtime.join("agentharborfs.sock");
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
        .env(
            "AGENTHARBORFS_INTERPOSE_RUNTIME_DIR_HINT",
            &interpose_runtime,
        )
        .env("AGENTHARBORFS_INTERPOSE_SOCKET_HINT", &interpose_socket)
        .current_dir(cwd)
        .output()
        .expect("ah agent sandbox spawn");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn write_sandbox_output_log(test_name: &str, stdout: &str, stderr: &str) -> PathBuf {
    let log_dir = ah_binary_path()
        .parent()
        .and_then(|target| target.parent())
        .unwrap_or_else(|| Path::new("target"))
        .join("test-logs")
        .join("ah-cli");
    std::fs::create_dir_all(&log_dir).expect("create ah-cli test log dir");
    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let path = log_dir.join(format!(
        "{test_name}-{}-{timestamp}.log",
        std::process::id()
    ));
    let body = format!("stdout:\n{stdout}\n\nstderr:\n{stderr}\n");
    std::fs::write(&path, body).expect("write sandbox output log");
    path
}

/// The interpose library may be loaded into helper processes before an
/// AgentHarborFS socket is configured. In that state every hook must degrade to the
/// native syscall; otherwise an unrelated metadata probe can break process
/// startup even though AgentHarborFS isolation was never requested for that process.
#[test]
fn linux_agentharborfs_interpose_statx_falls_back_without_configured_socket() {
    let shim = ah_binary_path()
        .parent()
        .expect("ah binary should have a target dir")
        .join("libagentharborfs_interpose_shim.so");
    assert!(
        shim.exists(),
        "interpose shim not found at {}",
        shim.display()
    );

    let native_root = ah_binary_path()
        .parent()
        .and_then(Path::parent)
        .unwrap_or_else(|| Path::new("target"))
        .join("test-logs")
        .join("ah-cli");
    std::fs::create_dir_all(&native_root).expect("create native statx test root");
    let native_dir = tempfile::Builder::new()
        .prefix("agentharborfs-no-socket-statx-")
        .tempdir_in(&native_root)
        .expect("create native statx test directory");
    let native_file = native_dir.path().join("native.txt");
    let payload = b"native-statx-fallback\n";
    std::fs::write(&native_file, payload).expect("write native statx test file");

    let output = Command::new("stat")
        .arg("--format=%s")
        .arg(&native_file)
        .env("LD_PRELOAD", &shim)
        .env("AGENTHARBORFS_INTERPOSE_LOG", "1")
        .env_remove("AGENTHARBORFS_INTERPOSE_SOCKET")
        .env_remove("AGENTHARBORFS_INTERPOSE_EXE")
        .env_remove("AGENTHARBORFS_INTERPOSE_FAIL_FAST")
        .env_remove("AGENTHARBORFS_INTERPOSE_REMOTE")
        .output()
        .expect("run stat with unconfigured interpose shim");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let log_path = write_sandbox_output_log(
        "linux_agentharborfs_interpose_statx_falls_back_without_configured_socket",
        &stdout,
        &stderr,
    );

    assert!(
        output.status.success(),
        "native statx fallback exited with {}; log: {}",
        output.status,
        log_path.display()
    );
    assert_eq!(
        stdout.trim(),
        payload.len().to_string(),
        "stat reported the wrong native file size; log: {}",
        log_path.display()
    );
    assert!(
        stderr.contains("statx: socket not configured, falling back to native syscall"),
        "the statx fallback path was not exercised; log: {}",
        log_path.display()
    );
}

/// The core file-isolation assertion. Mirrors the Windows variant in
/// `sandbox_workspace_agentharborfs_windows.rs::assert_sandbox_does_not_leak`.
fn assert_sandbox_does_not_leak(provider: &str) {
    let daemon = ensure_agentharborfs_daemon();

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
         {}. This means the AgentHarborFS interpose shim did NOT intercept \
         the write — the Unix shim's libc / syscall hooks have \
         regressed or the daemon FD-forwarding flow is broken.\n\
         stderr:\n{stderr}",
        leaked.display()
    );
    assert!(
        !invocation_leak.exists(),
        "ISOLATION VIOLATION: `{marker}` written inside the sandbox \
         (provider = {provider}) leaked to the test process cwd at \
         {}. This indicates the sandbox reused stale AgentHarborFS interpose \
         state for a different repository or failed to honor the requested \
         working directory.\n\
         stderr:\n{stderr}",
        invocation_leak.display()
    );
    let _ = std::fs::remove_dir_all(test_interpose_runtime_dir());
}

/// Linux-side regression detector for the AgentHarborFS interpose mode.
/// Asserts that `ah agent sandbox --fs-snapshots agentharborfs-interpose --
/// bash -c 'touch <marker>'` does NOT leave `<marker>` on the host
/// workspace.
///
/// The Unix shim should already be hooking the relevant libc/syscall
/// surface and daemon-forwarding the open, so this test is expected
/// to pass on a healthy Linux build. If it fails, it surfaces a
/// previously-hidden Unix-shim bug — do NOT add `#[ignore]` or weaken
/// the assertion; investigate the failure.
#[test]
fn linux_sandbox_agentharborfs_interpose_does_not_leak_writes() {
    assert_sandbox_does_not_leak("agentharborfs-interpose");
}

#[test]
fn linux_sandbox_agentharborfs_interpose_supports_large_bash_here_strings() {
    let daemon = ensure_agentharborfs_daemon();
    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let _ = std::fs::remove_dir_all(test_interpose_runtime_dir());

    // Bash materializes sufficiently large here-strings through `mkstemp` in
    // the sandbox's native temporary directory. Exercise a payload large
    // enough to use that path instead of Bash's in-memory pipe fast path.
    let bash_cmd = r#"set -euo pipefail
export TMPDIR=/tmp
payload=$(head -c 100000 /dev/zero | tr '\0' x)
grep -q '^x' <<<"$payload"
printf 'large-here-string-ok %s\n' "${#payload}"
"#;
    let (rc, stdout, stderr) = run_sandbox(
        &ah,
        workspace.path(),
        "agentharborfs-interpose",
        bash_cmd,
        daemon.socket_path(),
    );
    let log_path = write_sandbox_output_log(
        "linux_sandbox_agentharborfs_interpose_supports_large_bash_here_strings",
        &stdout,
        &stderr,
    );

    assert_eq!(
        rc,
        0,
        "large Bash here-string exited non-zero ({rc}); log: {}",
        log_path.display()
    );
    assert!(
        stdout.contains("large-here-string-ok 100000"),
        "large Bash here-string did not preserve its complete payload; log: {}",
        log_path.display()
    );

    let _ = std::fs::remove_dir_all(test_interpose_runtime_dir());
}

#[test]
fn linux_sandbox_agentharborfs_interpose_recreates_recursively_removed_directory() {
    let daemon = ensure_agentharborfs_daemon();
    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let source = workspace.path().join("source/test");
    std::fs::create_dir_all(&source).expect("create recursive-copy source directory");
    std::fs::write(source.join("payload.txt"), "recursive-copy-payload\n")
        .expect("write recursive-copy source payload");
    let _ = std::fs::remove_dir_all(test_interpose_runtime_dir());

    // GNU cp opens an existing destination directory before creating its
    // children. The second copy must observe the recursive rm's whiteout,
    // recreate the destination root, and never reopen the stale lower entry.
    let bash_cmd = r#"set -euo pipefail
rm -rf copied
cp -r source copied
rm -rf copied
cp -r source copied
test "$(cat copied/test/payload.txt)" = recursive-copy-payload
rm -rf copied
printf 'recursive-directory-recreate-ok\n'
"#;
    let (rc, stdout, stderr) = run_sandbox(
        &ah,
        workspace.path(),
        "agentharborfs-interpose",
        bash_cmd,
        daemon.socket_path(),
    );
    let log_path = write_sandbox_output_log(
        "linux_sandbox_agentharborfs_interpose_recreates_recursively_removed_directory",
        &stdout,
        &stderr,
    );

    assert_eq!(
        rc,
        0,
        "recursive remove-and-recreate exited non-zero ({rc}); log: {}",
        log_path.display()
    );
    assert!(
        stdout.contains("recursive-directory-recreate-ok"),
        "recursive remove-and-recreate did not preserve the copied payload; log: {}",
        log_path.display()
    );
    let leaked_payload = workspace.path().join("copied/test/payload.txt");
    assert!(
        !leaked_payload.exists(),
        "recursive copy leaked its payload into the host workspace at {}; log: {}",
        leaked_payload.display(),
        log_path.display()
    );

    let _ = std::fs::remove_dir_all(workspace.path().join("copied"));
    let _ = std::fs::remove_dir_all(test_interpose_runtime_dir());
}

#[test]
fn linux_sandbox_agentharborfs_interpose_access_sees_overlay_git_config() {
    let daemon = ensure_agentharborfs_daemon();
    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();
    let _ = std::fs::remove_dir_all(test_interpose_runtime_dir());

    let bash_cmd = "\
        set -euo pipefail; \
        mkdir nested; \
        cd nested; \
        git init -q; \
        git remote add origin https://example.invalid/csources_v3.git; \
        test -r .git/config; \
        git remote -v";
    let (rc, stdout, stderr) = run_sandbox(
        &ah,
        ws_path,
        "agentharborfs-interpose",
        bash_cmd,
        daemon.socket_path(),
    );
    let log_path = write_sandbox_output_log(
        "linux_sandbox_agentharborfs_interpose_access_sees_overlay_git_config",
        &stdout,
        &stderr,
    );

    assert_eq!(
        rc,
        0,
        "interposed git remote/access workflow exited non-zero ({rc}); log: {}",
        log_path.display()
    );
    assert!(
        stdout.contains("origin\thttps://example.invalid/csources_v3.git (fetch)"),
        "git remote -v did not report the overlay-created remote; log: {}",
        log_path.display()
    );
    assert!(
        !ws_path.join("nested/.git/config").exists(),
        "overlay-created .git/config leaked to host workspace; log: {}",
        log_path.display()
    );

    let _ = std::fs::remove_dir_all(test_interpose_runtime_dir());
}

#[test]
fn linux_sandbox_agentharborfs_interpose_statx_sees_lower_only_nested_directory() {
    let daemon = ensure_agentharborfs_daemon();
    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();
    let lower_dir = ws_path.join("lib/std/private");
    std::fs::create_dir_all(&lower_dir).expect("create lower-only nested directory");
    std::fs::write(lower_dir.join("since.nim"), "discard\n").expect("write lower-only file");
    let _ = std::fs::remove_dir_all(test_interpose_runtime_dir());

    let bash_cmd = "\
        set -euo pipefail; \
        test -f lib/std/private/since.nim; \
        ls -ld lib/std/private; \
        ls lib/std/private | grep -Fx since.nim";
    let (rc, stdout, stderr) = run_sandbox(
        &ah,
        ws_path,
        "agentharborfs-interpose",
        bash_cmd,
        daemon.socket_path(),
    );
    let log_path = write_sandbox_output_log(
        "linux_sandbox_agentharborfs_interpose_statx_sees_lower_only_nested_directory",
        &stdout,
        &stderr,
    );

    assert_eq!(
        rc,
        0,
        "interposed statx/ls workflow exited non-zero ({rc}); log: {}",
        log_path.display()
    );
    assert!(
        stdout.contains("since.nim"),
        "ls did not report the lower-only file; log: {}",
        log_path.display()
    );

    let _ = std::fs::remove_dir_all(test_interpose_runtime_dir());
}

#[test]
fn linux_sandbox_agentharborfs_interpose_find_stats_lower_only_entries_after_fcntl_dupfd() {
    let daemon = ensure_agentharborfs_daemon();
    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();
    std::fs::create_dir_all(ws_path.join("lib/arch")).expect("create lower-only arch dir");
    std::fs::create_dir_all(ws_path.join("lib/pure")).expect("create lower-only pure dir");
    std::fs::create_dir_all(ws_path.join("lib/std")).expect("create lower-only std dir");
    std::fs::write(ws_path.join("lib/stdlib.nimble"), "version = \"0.0.0\"\n")
        .expect("write lower-only nimble file");
    let _ = std::fs::remove_dir_all(test_interpose_runtime_dir());

    let bash_cmd = r#"set -euo pipefail
find lib -maxdepth 1 -name '*.nimble' -print > found.txt
grep -Fx lib/stdlib.nimble found.txt
find lib -maxdepth 1 -type d -print > dirs.txt
grep -Fx lib/arch dirs.txt
grep -Fx lib/pure dirs.txt
grep -Fx lib/std dirs.txt
cat >agentharborfs-glob-probe.c <<'C'
#include <glob.h>
#include <stdio.h>

int main(void) {
    glob_t g = {0};
    int rc = glob("lib/*.nimble", 0, NULL, &g);
    if (rc != 0) {
        return rc;
    }
    for (size_t i = 0; i < g.gl_pathc; i++) {
        puts(g.gl_pathv[i]);
    }
    globfree(&g);
    return 0;
}
C
TMPDIR=/tmp cc agentharborfs-glob-probe.c -o agentharborfs-glob-probe
./agentharborfs-glob-probe | tee glob.txt
grep -Fx lib/stdlib.nimble glob.txt
"#;
    let (rc, stdout, stderr) = run_sandbox(
        &ah,
        ws_path,
        "agentharborfs-interpose",
        bash_cmd,
        daemon.socket_path(),
    );
    let log_path = write_sandbox_output_log(
        "linux_sandbox_agentharborfs_interpose_find_stats_lower_only_entries_after_fcntl_dupfd",
        &stdout,
        &stderr,
    );

    assert_eq!(
        rc,
        0,
        "interposed find/fcntl workflow exited non-zero ({rc}); log: {}",
        log_path.display()
    );
    assert!(
        stdout.contains("lib/stdlib.nimble"),
        "find did not report the lower-only nimble package file; log: {}",
        log_path.display()
    );

    let _ = std::fs::remove_dir_all(test_interpose_runtime_dir());
}

#[test]
fn linux_sandbox_agentharborfs_interpose_fresh_branch_does_not_see_stale_backstore_entries() {
    let daemon = ensure_agentharborfs_daemon();
    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();
    let _ = std::fs::remove_dir_all(test_interpose_runtime_dir());

    let seed_cmd = r#"set -euo pipefail
mkdir -p dist/nimble/vendor/checksums
printf '[submodule "vendor/checksums"]\n\tpath = vendor/checksums\n\turl = https://example.invalid/checksums.git\n' > dist/nimble/.gitmodules
printf 'gitdir: ../../.git/modules/vendor/checksums\n' > dist/nimble/vendor/checksums/.git
test -e dist/nimble/.gitmodules
"#;
    let (rc, stdout, stderr) = run_sandbox(
        &ah,
        ws_path,
        "agentharborfs-interpose",
        seed_cmd,
        daemon.socket_path(),
    );
    let log_path = write_sandbox_output_log(
        "linux_sandbox_agentharborfs_interpose_fresh_branch_does_not_see_stale_backstore_entries_seed",
        &stdout,
        &stderr,
    );
    assert_eq!(
        rc,
        0,
        "interposed stale-backstore seed workflow exited non-zero ({rc}); log: {}",
        log_path.display()
    );
    assert!(
        !ws_path.join("dist/nimble/.gitmodules").exists(),
        "seeded .gitmodules leaked to host workspace; log: {}",
        log_path.display()
    );

    let fresh_cmd = r#"set -euo pipefail
test ! -e dist/nimble/.gitmodules
test ! -e dist/nimble/vendor/checksums/.git
if find dist -name .gitmodules -print 2>/dev/null | grep -q .; then
    exit 3
fi
"#;
    let (rc, stdout, stderr) = run_sandbox(
        &ah,
        ws_path,
        "agentharborfs-interpose",
        fresh_cmd,
        daemon.socket_path(),
    );
    let log_path = write_sandbox_output_log(
        "linux_sandbox_agentharborfs_interpose_fresh_branch_does_not_see_stale_backstore_entries_fresh",
        &stdout,
        &stderr,
    );
    assert_eq!(
        rc,
        0,
        "fresh interposed branch saw stale backstore entries ({rc}); log: {}",
        log_path.display()
    );

    let _ = std::fs::remove_dir_all(test_interpose_runtime_dir());
}

#[test]
fn linux_sandbox_agentharborfs_interpose_realpath_sees_lower_only_file() {
    let daemon = ensure_agentharborfs_daemon();
    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();
    let lower_dir = ws_path.join("lib/std/private");
    std::fs::create_dir_all(&lower_dir).expect("create lower-only nested directory");
    std::fs::write(lower_dir.join("since.nim"), "discard\n").expect("write lower-only file");
    let _ = std::fs::remove_dir_all(test_interpose_runtime_dir());

    let probe_source = r#"#include <errno.h>
#include <stdio.h>
#include <stdlib.h>

int main(int argc, char **argv) {
    if (argc != 2) {
        return 64;
    }
    errno = ENOENT;
    char *resolved = realpath(argv[1], NULL);
    if (resolved == NULL) {
        perror("realpath");
        return 2;
    }
    puts(resolved);
    free(resolved);
    return 0;
}
"#;
    std::fs::write(ws_path.join("agentharborfs-realpath-probe.c"), probe_source)
        .expect("write realpath probe source");
    let compile = Command::new("cc")
        .args([
            "agentharborfs-realpath-probe.c",
            "-o",
            "agentharborfs-realpath-probe",
        ])
        .current_dir(ws_path)
        .output()
        .expect("compile realpath probe");
    let compile_stdout = String::from_utf8_lossy(&compile.stdout);
    let compile_stderr = String::from_utf8_lossy(&compile.stderr);
    if !compile.status.success() {
        let log_path = write_sandbox_output_log(
            "linux_sandbox_agentharborfs_interpose_realpath_sees_lower_only_file",
            &compile_stdout,
            &compile_stderr,
        );
        panic!(
            "compile realpath probe failed with {}; log: {}",
            compile.status,
            log_path.display()
        );
    }

    // Compiling the fixture on the host keeps the sandbox workload focused on
    // the realpath contract. Running cc under interposition adds hundreds of
    // unrelated loader and linker operations that can starve the per-test
    // daemon under a full workspace I/O burst.
    let bash_cmd = r#"set -euo pipefail
# Executables are launched from the branch backstore. Materialize the host-built
# lower fixture with one copy instead of compiling it through the interposer.
cp agentharborfs-realpath-probe agentharborfs-realpath-probe-overlay
resolved=$(./agentharborfs-realpath-probe-overlay lib/std/private/since.nim)
test "$resolved" = "$PWD/lib/std/private/since.nim"
printf '%s\n' "$resolved"
"#;
    let (rc, sandbox_stdout, sandbox_stderr) = run_sandbox(
        &ah,
        ws_path,
        "agentharborfs-interpose",
        bash_cmd,
        daemon.socket_path(),
    );
    let stdout = format!("host cc:\n{compile_stdout}\nsandbox:\n{sandbox_stdout}");
    let stderr = format!("host cc:\n{compile_stderr}\nsandbox:\n{sandbox_stderr}");
    let log_path = write_sandbox_output_log(
        "linux_sandbox_agentharborfs_interpose_realpath_sees_lower_only_file",
        &stdout,
        &stderr,
    );

    assert_eq!(
        rc,
        0,
        "interposed realpath workflow exited non-zero ({rc}); log: {}",
        log_path.display()
    );
    assert!(
        sandbox_stdout.contains("lib/std/private/since.nim"),
        "realpath did not report the lower-only file; log: {}",
        log_path.display()
    );

    let _ = std::fs::remove_dir_all(test_interpose_runtime_dir());
}

#[test]
fn linux_sandbox_agentharborfs_interpose_can_execute_overlay_created_binary() {
    let daemon = ensure_agentharborfs_daemon();
    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();
    let _ = std::fs::remove_dir_all(test_interpose_runtime_dir());

    let bash_cmd = "\
        set -euo pipefail; \
        mkdir -p bin; \
        printf '#!/usr/bin/env bash\\necho overlay-exec-ok\\n' > bin/generated-tool; \
        chmod +x bin/generated-tool; \
        test -x bin/generated-tool; \
        ./bin/generated-tool";
    let (rc, stdout, stderr) = run_sandbox(
        &ah,
        ws_path,
        "agentharborfs-interpose",
        bash_cmd,
        daemon.socket_path(),
    );
    let log_path = write_sandbox_output_log(
        "linux_sandbox_agentharborfs_interpose_can_execute_overlay_created_binary",
        &stdout,
        &stderr,
    );

    assert_eq!(
        rc,
        0,
        "overlay-created executable failed to run ({rc}); log: {}",
        log_path.display()
    );
    assert!(
        stdout.contains("overlay-exec-ok"),
        "overlay-created executable did not produce expected output; log: {}",
        log_path.display()
    );
    assert!(
        !ws_path.join("bin/generated-tool").exists(),
        "overlay-created executable leaked to host workspace; log: {}",
        log_path.display()
    );

    let _ = std::fs::remove_dir_all(test_interpose_runtime_dir());
}
