// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(target_os = "macos")]

//! macOS file-isolation integration tests for `ah sandbox` with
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
//! The macOS shim (in `crates/agentharborfs-interpose-shim/src/macos/`)
//! hooks the Darwin libc / syscall surface (`open`, `openat`,
//! `fcntl`, etc.) per `macOS-FS-Hooks.md`, and forwards path-level
//! opens to the AgentHarborFS daemon over a Unix socket using `SCM_RIGHTS`.
//! This test pins the end-to-end property by:
//!
//!   1. Invoking the real `ah sandbox` binary as a subprocess.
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
//! The test requires an AgentHarborFS daemon socket reachable via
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

/// Resolve an AgentHarborFS daemon socket path, or `None` when the daemon
/// isn't available — the test skips in that case.
fn resolve_agentharborfs_socket_path() -> Option<PathBuf> {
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

/// Run `ah sandbox --fs-snapshots <provider> -- bash -c '<cmd>'`
/// and return (exit_code, stdout, stderr). Inherits the daemon-socket
/// env var.
fn run_sandbox(
    ah: &std::path::Path,
    cwd: &std::path::Path,
    provider: &str,
    bash_cmd: &str,
    socket_path: &std::path::Path,
) -> (i32, String, String) {
    use ah_process_output::ReliableOutput;
    let output = Command::new(ah)
        .args([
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
        .reliable_output()
        .expect("ah sandbox spawn");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// The core file-isolation assertion. Mirrors the Windows variant in
/// `sandbox_workspace_agentharborfs_windows.rs::assert_sandbox_does_not_leak`.
fn assert_sandbox_does_not_leak(provider: &str) {
    let Some(socket_path) = resolve_agentharborfs_socket_path() else {
        tracing::warn!(
            "[skip] AgentHarborFS daemon socket not available — set \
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

    let (rc, stdout, stderr) = run_sandbox(&ah, ws_path, provider, &bash_cmd, &socket_path);

    assert_eq!(
        rc, 0,
        "ah sandbox --fs-snapshots {provider} exited non-zero ({rc}).\n\
         stdout:\n{stdout}\n\
         stderr:\n{stderr}",
    );

    let leaked = ws_path.join(&marker);
    assert!(
        !leaked.exists(),
        "ISOLATION VIOLATION: `{marker}` written inside the sandbox \
         (provider = {provider}) leaked to the host workspace at \
         {}. This means the AgentHarborFS interpose shim did NOT intercept \
         the write — the macOS shim's libc/syscall hooks have \
         regressed or the daemon FD-forwarding flow is broken.\n\
         stderr:\n{stderr}",
        leaked.display()
    );
}

/// macOS-side regression detector for the AgentHarborFS interpose mode.
/// Asserts that `ah sandbox --fs-snapshots agentharborfs-interpose --
/// bash -c 'touch <marker>'` does NOT leave `<marker>` on the host
/// workspace.
///
/// The macOS shim should already be hooking the relevant libc/syscall
/// surface and daemon-forwarding the open, so this test is expected
/// to pass on a healthy macOS build. If it fails, it surfaces a
/// previously-hidden macOS-shim bug — do NOT add `#[ignore]` or
/// weaken the assertion; investigate the failure.
#[test]
fn macos_sandbox_agentharborfs_interpose_does_not_leak_writes() {
    assert_sandbox_does_not_leak("agentharborfs-interpose");
}

/// Regression for sequential AgentHarborFS interpose consumers that use one
/// supervised daemon for different repository roots. The provider must
/// remount the daemon for the requested repo instead of blindly
/// connecting to the currently-running interpose socket from daemon
/// status.
#[test]
fn macos_sandbox_agentharborfs_interpose_switches_repo_roots() {
    let Some(socket_path) = resolve_agentharborfs_socket_path() else {
        tracing::warn!(
            "[skip] AgentHarborFS daemon socket not available for interpose repo-switch test"
        );
        return;
    };

    let ah = ah_binary_path();
    let first = fresh_git_workspace();
    let second = fresh_git_workspace();
    std::fs::write(first.path().join("repo_identity.txt"), "first\n")
        .expect("write first repo identity");
    std::fs::write(second.path().join("repo_identity.txt"), "second\n")
        .expect("write second repo identity");

    let (first_rc, first_stdout, first_stderr) = run_sandbox(
        &ah,
        first.path(),
        "agentharborfs-interpose",
        "cat repo_identity.txt",
        &socket_path,
    );
    assert_eq!(
        first_rc, 0,
        "first interpose sandbox failed ({first_rc}).\nstdout:\n{first_stdout}\nstderr:\n{first_stderr}",
    );
    assert_eq!(first_stdout.trim(), "first");

    let (second_rc, second_stdout, second_stderr) = run_sandbox(
        &ah,
        second.path(),
        "agentharborfs-interpose",
        "cat repo_identity.txt",
        &socket_path,
    );
    assert_eq!(
        second_rc, 0,
        "second interpose sandbox failed ({second_rc}).\nstdout:\n{second_stdout}\nstderr:\n{second_stderr}",
    );
    assert_eq!(
        second_stdout.trim(),
        "second",
        "interpose sandbox reused a stale daemon lower root.\nstdout:\n{second_stdout}\nstderr:\n{second_stderr}",
    );
}

/// Regression for macOS `cp -R`/`cp -pR`, which uses high-level
/// copyfile/clonefile paths for data and metadata. The interpose shim
/// must route those path-based copies through AgentHarborFS using daemon-
/// absolute paths while also keeping the kernel-visible workspace in
/// sync so subsequent timestamp updates and removals observe the same
/// tree.
#[test]
fn macos_sandbox_agentharborfs_interpose_recursive_copy_stays_consistent() {
    let Some(socket_path) = resolve_agentharborfs_socket_path() else {
        tracing::warn!("[skip] AgentHarborFS daemon socket not available for recursive-copy test");
        return;
    };

    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();
    std::fs::create_dir_all(ws_path.join("source/nested")).expect("create source tree");
    std::fs::write(ws_path.join("source/root.txt"), "root\n").expect("write root file");
    std::fs::write(ws_path.join("source/nested/leaf.txt"), "leaf\n").expect("write leaf file");

    let (rc, stdout, stderr) = run_sandbox(
        &ah,
        ws_path,
        "agentharborfs-interpose",
        "cp -pR source copied && test -f copied/root.txt && test -f copied/nested/leaf.txt && rm -rf copied && test ! -e copied",
        &socket_path,
    );
    assert_eq!(
        rc, 0,
        "recursive copy inside interpose sandbox failed ({rc}).\nstdout:\n{stdout}\nstderr:\n{stderr}",
    );
    assert!(
        !ws_path.join("copied").exists(),
        "recursive copy leaked into host workspace despite sandbox removal.\nstdout:\n{stdout}\nstderr:\n{stderr}",
    );
}

/// Regression for parallel build tools such as GNU make. The macOS
/// interpose launcher exports `TMPDIR` to the real prepared backstore;
/// make uses that directory for its jobserver FIFO. The temp directory
/// must therefore support kernel FIFO semantics, and the launcher must
/// not leave logical workspace residue behind.
#[test]
fn macos_sandbox_agentharborfs_interpose_tmpdir_supports_fifos_without_residue() {
    let Some(socket_path) = resolve_agentharborfs_socket_path() else {
        tracing::warn!("[skip] AgentHarborFS daemon socket not available for tmpdir FIFO test");
        return;
    };

    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();

    let (rc, stdout, stderr) = run_sandbox(
        &ah,
        ws_path,
        "agentharborfs-interpose",
        "test -d \"$TMPDIR\" && mkfifo \"$TMPDIR/jobserver\" && test -p \"$TMPDIR/jobserver\" && rm \"$TMPDIR/jobserver\"",
        &socket_path,
    );
    assert_eq!(
        rc, 0,
        "TMPDIR FIFO creation inside interpose sandbox failed ({rc}).\nstdout:\n{stdout}\nstderr:\n{stderr}",
    );
    assert!(
        !ws_path.join(".ah-tmp").exists(),
        "interpose sandbox left .ah-tmp residue in host workspace.\nstdout:\n{stdout}\nstderr:\n{stderr}",
    );
}

/// Regression for tools that call `getcwd(3)` after entering a directory
/// created through AgentHarborFS interpose. Git treats an unresolved cwd as fatal,
/// so the shim must synthesize cwd from its tracked logical path when the
/// kernel cannot resolve an overlay-only directory.
#[test]
fn macos_sandbox_agentharborfs_interpose_git_getcwd_in_created_dir() {
    let Some(socket_path) = resolve_agentharborfs_socket_path() else {
        tracing::warn!("[skip] AgentHarborFS daemon socket not available for git getcwd test");
        return;
    };

    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();

    let (rc, stdout, stderr) = run_sandbox(
        &ah,
        ws_path,
        "agentharborfs-interpose",
        "mkdir overlay-dir && cd overlay-dir && git init -q && git status --short >/dev/null && cd .. && rm -rf overlay-dir && test ! -e overlay-dir",
        &socket_path,
    );
    assert_eq!(
        rc, 0,
        "git getcwd inside interpose-created directory failed ({rc}).\nstdout:\n{stdout}\nstderr:\n{stderr}",
    );
    assert!(
        !ws_path.join("overlay-dir").exists(),
        "interpose sandbox left overlay-dir residue in host workspace.\nstdout:\n{stdout}\nstderr:\n{stderr}",
    );
}

/// Regression for LLVM/clang under active macOS AgentHarborFS interpose.
/// The shim must not interpose Darwin's variadic `fcntl(2)` with a
/// fixed-arity hook: clang uses pointer-valued commands while building
/// its compilation jobs, and corrupt forwarding used to crash with
/// SIGBUS before producing the object file.
#[test]
fn macos_sandbox_agentharborfs_interpose_compiles_c_without_leaking_outputs() {
    use ah_process_output::ReliableOutput;
    let Some(socket_path) = resolve_agentharborfs_socket_path() else {
        tracing::warn!("[skip] AgentHarborFS daemon socket not available for clang interpose test");
        return;
    };
    if Command::new("cc").arg("--version").reliable_output().is_err() {
        tracing::warn!("[skip] cc is not available for clang interpose test");
        return;
    }

    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();
    std::fs::write(
        ws_path.join("compile_check.c"),
        r#"#include <mach-o/dyld.h>
#include <stdio.h>
#include <string.h>

int main(void) {
    char path[4096];
    unsigned int size = sizeof(path);
    if (_NSGetExecutablePath(path, &size) != 0) {
        fprintf(stderr, "_NSGetExecutablePath buffer too small: %u\n", size);
        return 2;
    }
    if (strstr(path, "agentharborfs-interpose/backstore") != NULL) {
        fprintf(stderr, "_NSGetExecutablePath exposed AgentHarborFS backstore path: %s\n", path);
        return 3;
    }
    if (strstr(path, "compile_check") == NULL) {
        fprintf(stderr, "_NSGetExecutablePath did not preserve executable name: %s\n", path);
        return 4;
    }
    puts("WORKSPACE_EXE_PATH_OK");
    return 0;
}
"#,
    )
    .expect("write compile check source");

    let (rc, stdout, stderr) = run_sandbox(
        &ah,
        ws_path,
        "agentharborfs-interpose",
        "cc compile_check.c -o compile_check && ./compile_check && rm compile_check",
        &socket_path,
    );
    assert_eq!(
        rc, 0,
        "C compilation inside interpose sandbox failed ({rc}).\nstdout:\n{stdout}\nstderr:\n{stderr}",
    );
    assert!(
        stdout.contains("WORKSPACE_EXE_PATH_OK"),
        "compiled executable did not report logical path.\nstdout:\n{stdout}\nstderr:\n{stderr}",
    );
    assert!(
        !ws_path.join("compile_check").exists(),
        "compiled executable leaked into host workspace.\nstdout:\n{stdout}\nstderr:\n{stderr}",
    );
    assert!(
        !ws_path.join(".ah-tmp").exists(),
        "interpose sandbox left .ah-tmp residue after C compilation.\nstdout:\n{stdout}\nstderr:\n{stderr}",
    );
}

/// Regression for daemon-mediated lower-file opens. The shim may issue failed
/// virtual lookups while resolving a path before ultimately returning a valid
/// daemon fd; successful interposed opens must clear that internal errno state
/// so libc callers such as Nim's `fopen` wrappers do not observe stale errors.
#[test]
fn macos_sandbox_agentharborfs_interpose_open_clears_errno_for_lower_file() {
    use ah_process_output::ReliableOutput;
    let Some(socket_path) = resolve_agentharborfs_socket_path() else {
        tracing::warn!("[skip] AgentHarborFS daemon socket not available for open errno test");
        return;
    };
    if Command::new("cc").arg("--version").reliable_output().is_err() {
        tracing::warn!("[skip] cc is not available for open errno test");
        return;
    }

    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();
    let lower_dir = ws_path.join("lib/std/private");
    std::fs::create_dir_all(&lower_dir).expect("create lower-only nested directory");
    std::fs::write(lower_dir.join("since.nim"), "discard\n").expect("write lower-only file");

    let bash_cmd = r#"set -euo pipefail
unset BASH_ENV
probe_c="$TMPDIR/agentharborfs-open-errno-probe.c"
probe_bin="$TMPDIR/agentharborfs-open-errno-probe"
cat >"$probe_c" <<'C'
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

/* Mach-O C symbols carry a leading underscore, so the asm label for the
   DARWIN_EXTSN variant must be "_realpath$DARWIN_EXTSN". Without the
   underscore the linker looks for "realpath$DARWIN_EXTSN" and fails with
   "Undefined symbols for architecture arm64" (the tbd exports the
   underscored form for arm64-macos), so the probe never builds and the
   sandbox command exits non-zero before the shim is ever exercised. */
extern char *realpath_darwin_extsn(const char *path, char *resolved)
  __asm("_realpath$DARWIN_EXTSN");

int main(void) {
  errno = ENOTDIR;
  int fd = open("lib/std/private/since.nim", O_RDONLY);
  if (fd < 0) {
    perror("open");
    return 2;
  }
  if (errno != 0) {
    fprintf(stderr, "open left stale errno=%d/%s\n", errno, strerror(errno));
    close(fd);
    return 3;
  }
  char fd_path[4096];
  if (fcntl(fd, F_GETPATH, fd_path) != 0) {
    perror("fcntl F_GETPATH");
    close(fd);
    return 4;
  }
  if (strstr(fd_path, "agentharborfs-interpose/backstore") != NULL) {
    fprintf(stderr, "F_GETPATH exposed AgentHarborFS backstore path: %s\n", fd_path);
    close(fd);
    return 5;
  }
  if (strstr(fd_path, "lib/std/private/since.nim") == NULL) {
    fprintf(stderr, "F_GETPATH did not preserve logical source path: %s\n", fd_path);
    close(fd);
    return 18;
  }
  close(fd);

  errno = ENOTDIR;
  char *resolved = realpath_darwin_extsn("lib/std/private/since.nim", NULL);
  if (resolved == NULL) {
    perror("realpath$DARWIN_EXTSN");
    return 19;
  }
  if (strstr(resolved, "agentharborfs-interpose/backstore") != NULL) {
    fprintf(stderr, "realpath$DARWIN_EXTSN exposed AgentHarborFS backstore path: %s\n", resolved);
    free(resolved);
    return 20;
  }
  if (strstr(resolved, "lib/std/private/since.nim") == NULL) {
    fprintf(stderr, "realpath$DARWIN_EXTSN did not preserve logical source path: %s\n", resolved);
    free(resolved);
    return 21;
  }
  free(resolved);

  FILE *daemon_fp = fopen("lib/std/private/since.nim", "rb");
  if (daemon_fp == NULL) {
    perror("fopen for fd reuse setup");
    return 6;
  }
  int daemon_fd = fileno(daemon_fp);
  if (daemon_fd < 0) {
    perror("fileno");
    fclose(daemon_fp);
    return 7;
  }
  if (fclose(daemon_fp) != 0) {
    perror("fclose");
    return 8;
  }

  char native_path[4096];
  const char *tmpdir = getenv("TMPDIR");
  if (tmpdir == NULL || tmpdir[0] == '\0') {
    fprintf(stderr, "TMPDIR is not set\n");
    return 9;
  }
  snprintf(native_path, sizeof(native_path), "%s/agentharborfs-native-fstat.txt", tmpdir);
  int write_fd = open(native_path, O_CREAT | O_TRUNC | O_WRONLY, 0600);
  if (write_fd < 0) {
    perror("create native temp");
    return 10;
  }
  if (write(write_fd, "native\n", 7) != 7) {
    perror("write native temp");
    close(write_fd);
    return 11;
  }
  close(write_fd);

  int native_fd = open(native_path, O_RDONLY);
  if (native_fd < 0) {
    perror("open native temp");
    return 12;
  }
  if (native_fd != daemon_fd) {
    fprintf(stderr, "expected native open to reuse daemon fd %d, got %d\n", daemon_fd, native_fd);
    close(native_fd);
    return 13;
  }
  struct stat st;
  if (fstat(native_fd, &st) != 0) {
    perror("fstat native temp");
    close(native_fd);
    return 14;
  }
  if ((st.st_mode & S_IFMT) != S_IFREG || (st.st_mode & 0777) != 0600 || st.st_size != 7) {
    fprintf(stderr, "native fstat used stale daemon metadata: mode=%o size=%lld\n",
            (unsigned)(st.st_mode & 07777), (long long)st.st_size);
    close(native_fd);
    return 15;
  }
  close(native_fd);

  errno = ENOTDIR;
  FILE *fp = fopen("lib/std/private/since.nim", "rb");
  if (fp == NULL) {
    perror("fopen");
    return 16;
  }
  if (errno != 0) {
    fprintf(stderr, "fopen left stale errno=%d/%s\n", errno, strerror(errno));
    fclose(fp);
    return 17;
  }
  fclose(fp);
  puts("OPEN_ERRNO_OK");
  return 0;
}
C
cc "$probe_c" -o "$probe_bin"
"$probe_bin"
"#;

    let (rc, stdout, stderr) = run_sandbox(
        &ah,
        ws_path,
        "agentharborfs-interpose",
        bash_cmd,
        &socket_path,
    );
    assert_eq!(
        rc, 0,
        "daemon-mediated open leaked stale errno ({rc}).\nstdout:\n{stdout}\nstderr:\n{stderr}",
    );
    assert!(
        stdout.contains("OPEN_ERRNO_OK"),
        "open errno probe did not complete.\nstdout:\n{stdout}\nstderr:\n{stderr}",
    );
}

/// Regression for build/test workloads that create a binary inside the
/// writable workspace and then execute it. Seatbelt `process-exec`
/// checks the executable's path independently from `file-write*`, so a
/// sandbox that allows writing the workspace but only executing system
/// paths breaks compiled project test suites on macOS.
#[test]
fn macos_sandbox_disable_can_execute_workspace_built_binary() {
    use ah_process_output::ReliableOutput;
    let ah = ah_binary_path();
    let workspace = fresh_git_workspace();
    let ws_path = workspace.path();

    let source = ws_path.join("workspace_exec_check.c");
    std::fs::write(
        &source,
        r#"#include <stdio.h>
int main(void) {
    puts("WORKSPACE_EXEC_OK");
    return 0;
}
"#,
    )
    .expect("write workspace exec source");

    let output = Command::new(ah)
        .args([
            "sandbox",
            "--fs-snapshots",
            "disable",
            "--",
            "bash",
            "-lc",
            "cc workspace_exec_check.c -o workspace_exec_check && ./workspace_exec_check",
        ])
        .current_dir(ws_path)
        .reliable_output()
        .expect("ah sandbox spawn");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "sandboxed workspace binary execution failed.\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("WORKSPACE_EXEC_OK"),
        "sandboxed workspace binary did not run.\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}
