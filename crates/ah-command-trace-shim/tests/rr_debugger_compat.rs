// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `rr` and ptrace debugger compatibility tests for `ah-command-trace-shim`
//! (`specs/Command-Execution-Tracing.md` § 10a).
//!
//! Covers:
//! 1. Non-vacuous baseline: a normal traced command under the same shim and
//!    recorder emits `CommandStart` and `CommandChunk`.
//! 2. Positive control 1 (direct `LD_PRELOAD` into `rr`): `rr record` +
//!    `rr replay -a` both inside and outside the shim environment, plus
//!    `rr dump -p` asserting zero pre-exec `getcwd`/`mmap` and zero `connect`.
//! 3. Positive control 2 (traced parent shell invoking `rr`): parent shell
//!    records `CommandStart` for `rr` while stripping only the command-trace
//!    shim from `rr`, and `rr record` + `rr replay -a` succeed.
//! 4. Positive control 3 (`strace` from a traced parent shell): `strace`
//!    stream of `/bin/true` contains zero recorder `connect` or `getcwd`.
//! 5. Debugger preload stripping preserves co-loaded isolation
//!    shims (`libagentharborfs_interpose_shim.so`) while stripping only the
//!    command-trace shim.
//! 6. Child-armed veto (§ 10a): a trace-only parent launching a debugger-named
//!    child whose child environment arms `AH_SAFETY_EXEC_VETO=1` does NOT strip
//!    the shim; the veto-armed child remains hooked and fails closed.
//! 7. Negative control (§ 8): setting `RUNNING_UNDER_RR=1` in child
//!    environment or naming a binary `rr` in a veto-armed session keeps
//!    tracing and veto enforcement active.

#![cfg(all(target_os = "linux", target_env = "gnu"))]

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ah_command_trace_proto::Request;
use ah_command_trace_server::test_utils::TestServer;

const CASE_LIMIT: Duration = Duration::from_secs(30);

/// When set to a truthy value (`1`/`true`), missing `rr`/`strace` binaries or
/// unavailable perf counters hard-fail the test instead of logging a loud skip.
const REQUIRE_REAL_DEBUGGER_ENV: &str = "AH_REQUIRE_REAL_DEBUGGER_TESTS";

fn require_real_debugger_tests() -> bool {
    std::env::var(REQUIRE_REAL_DEBUGGER_ENV).is_ok_and(|v| {
        let t = v.trim();
        !t.is_empty() && t != "0" && !t.eq_ignore_ascii_case("false")
    })
}

fn skip_or_fail_debugger(test_name: &str, reason: &str) {
    if require_real_debugger_tests() {
        panic!("{test_name}: {reason} ({REQUIRE_REAL_DEBUGGER_ENV} is set; refusing to skip)");
    }
    eprintln!("SKIP [rr_debugger_compat::{test_name}]: {reason}");
}

fn shim() -> String {
    let path = ah_safety_harness::locate_command_trace_shim()
        .expect("the built command-trace shim")
        .display()
        .to_string();
    eprintln!("[loaded-shim] {path}");
    path
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn wait_for_socket(socket: &Path) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while std::os::unix::net::UnixStream::connect(socket).is_err() {
        assert!(Instant::now() < deadline, "the recorder never listened");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn server_requests(server: &TestServer) -> Vec<Request> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("inspect runtime");
    runtime.block_on(server.get_requests())
}

fn start_recorder(socket: &Path) -> TestServer {
    let server = TestServer::new(socket);
    let serving = server.clone();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("recorder runtime");
        let _ = runtime.block_on(serving.run());
    });
    wait_for_socket(socket);
    server
}

fn run_bounded(cmd: &mut Command, label: &str) -> std::process::Output {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("spawn {label}: {e}"));
    let mut stdout_pipe = child.stdout.take().expect("piped stdout");
    let mut stderr_pipe = child.stderr.take().expect("piped stderr");
    let stdout_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout_pipe.read_to_end(&mut buf);
        buf
    });
    let stderr_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr_pipe.read_to_end(&mut buf);
        buf
    });

    let deadline = Instant::now() + CASE_LIMIT;
    let status = loop {
        if let Some(status) = child.try_wait().unwrap_or_else(|e| panic!("try_wait {label}: {e}")) {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{label} exceeded {CASE_LIMIT:?}");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let stdout = stdout_reader.join().expect("join stdout reader");
    let stderr = stderr_reader.join().expect("join stderr reader");
    std::process::Output {
        status,
        stdout,
        stderr,
    }
}

fn rr_preflight_supported(rr: &Path, true_bin: &Path) -> bool {
    let dir = tempfile::Builder::new().prefix("rr-preflight").tempdir().expect("temp dir");
    let out = run_bounded(
        Command::new(rr)
            .args(["--fatal-errors", "record", "--bind-to-cpu=0"])
            .arg(true_bin)
            .env("_RR_TRACE_DIR", dir.path())
            .env_remove("LD_PRELOAD"),
        "rr preflight record",
    );
    if !out.status.success() {
        return false;
    }
    let replay = run_bounded(
        Command::new(rr)
            .args(["--fatal-errors", "replay", "-a"])
            .env("_RR_TRACE_DIR", dir.path())
            .env_remove("LD_PRELOAD"),
        "rr preflight replay",
    );
    replay.status.success()
}

/// Compile a minimal C shared library that registers an enabled non-strippable
/// propagation node in `__STACKABLE_PROPAGATION_REGISTRY`, modeling a
/// co-loaded isolation shim.
fn build_isolation_shim_fixture(dir: &Path) -> PathBuf {
    let src = dir.join("iso_fixture.c");
    let out = dir.join("libagentharborfs_interpose_shim.so");
    std::fs::write(
        &src,
        r#"
#define _GNU_SOURCE
#include <dlfcn.h>
#include <pthread.h>
#include <stdbool.h>
#include <stddef.h>

struct PropagationNode {
    struct PropagationNode *next;
    const char *library_path;
    _Atomic bool enabled;
};

struct PropagationRegistry {
    pthread_mutex_t lock;
    struct PropagationNode *head;
};

static struct PropagationNode fixture_node = { NULL, NULL, true };

__attribute__((constructor))
static void register_fixture(void) {
    Dl_info info;
    if (dladdr(&fixture_node, &info) == 0 || info.dli_fname == NULL) {
        return;
    }
    fixture_node.library_path = info.dli_fname;
    struct PropagationRegistry *reg =
        (struct PropagationRegistry *)dlsym(RTLD_DEFAULT, "__STACKABLE_PROPAGATION_REGISTRY");
    if (reg == NULL) {
        return;
    }
    if (pthread_mutex_lock(&reg->lock) != 0) {
        return;
    }
    fixture_node.next = reg->head;
    reg->head = &fixture_node;
    pthread_mutex_unlock(&reg->lock);
}
"#,
    )
    .expect("write fixture C source");

    let cc = find_in_path("cc")
        .or_else(|| find_in_path("gcc"))
        .or_else(|| find_in_path("clang"))
        .expect("C compiler in PATH");
    let compile = run_bounded(
        Command::new(cc)
            .args(["-shared", "-fPIC", "-O2", "-o"])
            .arg(&out)
            .arg(&src)
            .args(["-ldl", "-lpthread"]),
        "compile isolation shim fixture",
    );
    assert!(
        compile.status.success(),
        "failed to compile fixture: {}",
        String::from_utf8_lossy(&compile.stderr)
    );
    out
}

/// Non-vacuous baseline: a normal traced command under the shim emits
/// `CommandStart` and `CommandChunk` to the live recorder.
#[test]
fn baseline_normal_command_is_traced_under_the_same_shim() {
    let dir = tempfile::Builder::new().prefix("shim-baseline").tempdir().expect("temp dir");
    let socket = dir.path().join("rec.sock");
    let server = start_recorder(&socket);

    let payload = dir.path().join("canary.txt");
    std::fs::write(&payload, "shim-active-canary\n").expect("write canary");
    let cat_bin = find_in_path("cat").expect("cat binary in PATH");
    let script = format!("\"{}\" \"{}\"", cat_bin.display(), payload.display());

    let out = run_bounded(
        Command::new("/bin/sh")
            .args(["-c", &script])
            .env("AH_CMDTRACE_SOCKET", &socket)
            .env("AH_CMDTRACE_LOG", "0")
            .env("LD_PRELOAD", shim()),
        "baseline sh -> cat",
    );
    assert!(
        out.status.success(),
        "baseline command failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "shim-active-canary"
    );

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut saw_start = false;
    let mut saw_chunk = false;
    while Instant::now() < deadline {
        let msgs = server_requests(&server);
        saw_start = msgs.iter().any(|m| {
            matches!(
                m,
                Request::CommandStart(start)
                    if String::from_utf8_lossy(&start.executable).ends_with("cat")
            )
        });
        saw_chunk = msgs.iter().any(|m| {
            matches!(
                m,
                Request::CommandChunk(chunk)
                    if String::from_utf8_lossy(&chunk.data).contains("shim-active-canary")
            )
        });
        if saw_start && saw_chunk {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        saw_start,
        "baseline failed: recorder did not observe CommandStart for cat"
    );
    assert!(
        saw_chunk,
        "baseline failed: recorder did not observe shim-active-canary chunk"
    );
}

/// Positive control 1 (§ 10a): direct `LD_PRELOAD` of
/// `libah_command_trace_shim.so` into `rr record` produces a clean, portable
/// trace that replays cleanly both under the shim and outside it, with zero
/// pre-exec shim `getcwd`/`mmap` and zero `connect` in `rr dump -p`.
#[test]
fn rr_record_and_replay_succeed_with_shim_directly_preloaded() {
    let Some(rr) = find_in_path("rr") else {
        skip_or_fail_debugger(
            "rr_record_and_replay_succeed_with_shim_directly_preloaded",
            "rr binary not in PATH",
        );
        return;
    };
    let true_bin = find_in_path("true").expect("true binary in PATH");
    if !rr_preflight_supported(&rr, &true_bin) {
        skip_or_fail_debugger(
            "rr_record_and_replay_succeed_with_shim_directly_preloaded",
            "rr perf counters/ptrace unavailable in this kernel environment",
        );
        return;
    }

    let dir = tempfile::Builder::new().prefix("rr-direct-shim").tempdir().expect("temp dir");
    let socket = dir.path().join("rec.sock");
    let trace_dir = dir.path().join("traces");
    std::fs::create_dir_all(&trace_dir).expect("trace dir");
    let _server = start_recorder(&socket);

    let rec = run_bounded(
        Command::new(&rr)
            .args(["--fatal-errors", "record", "--bind-to-cpu=0"])
            .arg(&true_bin)
            .env("_RR_TRACE_DIR", &trace_dir)
            .env("AH_CMDTRACE_SOCKET", &socket)
            .env("AH_CMDTRACE_LOG", "0")
            .env("LD_PRELOAD", shim()),
        "rr record under shim",
    );
    assert!(
        rec.status.success(),
        "rr record failed under shim: stdout={} stderr={}",
        String::from_utf8_lossy(&rec.stdout),
        String::from_utf8_lossy(&rec.stderr)
    );

    let replay_in = run_bounded(
        Command::new(&rr)
            .args(["--fatal-errors", "replay", "-a"])
            .env("_RR_TRACE_DIR", &trace_dir)
            .env("AH_CMDTRACE_SOCKET", &socket)
            .env("AH_CMDTRACE_LOG", "0")
            .env("LD_PRELOAD", shim()),
        "rr replay under shim",
    );
    assert!(
        replay_in.status.success(),
        "rr replay (in-session) failed: stderr={}",
        String::from_utf8_lossy(&replay_in.stderr)
    );

    let replay_out = run_bounded(
        Command::new(&rr)
            .args(["--fatal-errors", "replay", "-a"])
            .env("_RR_TRACE_DIR", &trace_dir)
            .env_remove("LD_PRELOAD")
            .env_remove("AH_CMDTRACE_SOCKET"),
        "rr replay without shim",
    );
    assert!(
        replay_out.status.success(),
        "rr replay (out-of-session) failed: stderr={}",
        String::from_utf8_lossy(&replay_out.stderr)
    );

    let dump = run_bounded(
        Command::new(&rr)
            .args(["dump", "-p"])
            .arg(trace_dir.join("latest-trace"))
            .env_remove("LD_PRELOAD"),
        "rr dump",
    );
    assert!(dump.status.success(), "rr dump failed");
    let dump_text = String::from_utf8_lossy(&dump.stdout);
    let pre_exec = dump_text.split("SYSCALL: execve").next().unwrap_or("");
    assert!(
        !pre_exec.contains("SYSCALL: getcwd"),
        "shim injected getcwd before initial execve in rr trace:\n{pre_exec}"
    );
    assert!(
        !pre_exec.contains("SYSCALL: mmap"),
        "shim injected mmap before initial execve in rr trace:\n{pre_exec}"
    );
    assert!(
        !dump_text.contains("SYSCALL: connect"),
        "shim injected AF_UNIX connect into recorded rr tracee"
    );
}

/// Positive control 2 (§ 10a): launching `rr record` + `rr replay -a` from a
/// traced parent shell records the shell's `CommandStart` for `rr` while
/// withholding only the command-trace shim from `rr`.
#[test]
fn rr_launched_from_traced_shell_succeeds_and_parent_traces_rr_start() {
    let Some(rr) = find_in_path("rr") else {
        skip_or_fail_debugger(
            "rr_launched_from_traced_shell_succeeds_and_parent_traces_rr_start",
            "rr binary not in PATH",
        );
        return;
    };
    let true_bin = find_in_path("true").expect("true binary in PATH");
    if !rr_preflight_supported(&rr, &true_bin) {
        skip_or_fail_debugger(
            "rr_launched_from_traced_shell_succeeds_and_parent_traces_rr_start",
            "rr perf counters/ptrace unavailable in this kernel environment",
        );
        return;
    }

    let dir = tempfile::Builder::new().prefix("rr-shell-shim").tempdir().expect("temp dir");
    let socket = dir.path().join("rec.sock");
    let trace_dir = dir.path().join("traces");
    std::fs::create_dir_all(&trace_dir).expect("trace dir");
    let server = start_recorder(&socket);

    let script = format!(
        "\"{}\" --fatal-errors record --bind-to-cpu=0 \"{}\" && \"{}\" --fatal-errors replay -a",
        rr.display(),
        true_bin.display(),
        rr.display()
    );
    let out = run_bounded(
        Command::new("/bin/sh")
            .args(["-c", &script])
            .env("_RR_TRACE_DIR", &trace_dir)
            .env("AH_CMDTRACE_SOCKET", &socket)
            .env("AH_CMDTRACE_LOG", "0")
            .env("LD_PRELOAD", shim()),
        "sh running rr record + replay",
    );
    assert!(
        out.status.success(),
        "sh -> rr failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut saw_rr_start = false;
    while Instant::now() < deadline {
        saw_rr_start = server_requests(&server).iter().any(|m| {
            matches!(
                m,
                Request::CommandStart(start)
                    if String::from_utf8_lossy(&start.executable).ends_with("rr")
            )
        });
        if saw_rr_start {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        saw_rr_start,
        "parent shell should still trace CommandStart when launching rr"
    );
}

/// Positive control 3 (§ 10a): `strace` launched from a traced shell sees zero
/// recorder `connect` or `getcwd` calls.
#[test]
fn strace_from_traced_shell_has_zero_shim_recorder_syscalls() {
    let Some(strace) = find_in_path("strace") else {
        skip_or_fail_debugger(
            "strace_from_traced_shell_has_zero_shim_recorder_syscalls",
            "strace binary not in PATH",
        );
        return;
    };
    let true_bin = find_in_path("true").expect("true binary in PATH");

    let dir = tempfile::Builder::new().prefix("strace-shim").tempdir().expect("temp dir");
    let socket = dir.path().join("rec.sock");
    let _server = start_recorder(&socket);

    let script = format!(
        "\"{}\" -e trace=socket,connect,getcwd \"{}\"",
        strace.display(),
        true_bin.display()
    );
    let out = run_bounded(
        Command::new("/bin/sh")
            .args(["-c", &script])
            .env("AH_CMDTRACE_SOCKET", &socket)
            .env("AH_CMDTRACE_LOG", "0")
            .env("LD_PRELOAD", shim()),
        "sh running strace",
    );
    assert!(
        out.status.success(),
        "strace failed: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.contains("rec.sock"),
        "shim polluted strace output with recorder socket connect:\n{stderr}"
    );
    assert!(
        !stderr.contains("getcwd("),
        "shim polluted strace output with getcwd:\n{stderr}"
    );
}

/// § 10a: spawning a debugger target path under trace-only policy
/// strips ONLY the command-trace shim while keeping co-loaded isolation shims
/// intact in `LD_PRELOAD` across both `LD_PRELOAD` orders, symlinked paths,
/// and the real `libagentharborfs_interpose_shim.so`.
#[test]
fn debugger_strip_preserves_co_loaded_isolation_shim() {
    let dir = tempfile::Builder::new().prefix("dbg-iso").tempdir().expect("temp dir");
    let iso = build_isolation_shim_fixture(dir.path());
    let cmdtrace = shim();
    let iso_str = iso.display().to_string();

    let symlink_shim = dir.path().join("libcmdtrace_symlink.so");
    std::os::unix::fs::symlink(&cmdtrace, &symlink_shim).expect("create symlink to shim");
    let symlink_str = symlink_shim.display().to_string();

    // Copy `/bin/sh` to a binary named `gdb` so we can inspect the child's LD_PRELOAD.
    let sh_path = std::fs::canonicalize("/bin/sh").expect("canonical /bin/sh");
    let dbg_sh = dir.path().join("gdb");
    std::fs::copy(&sh_path, &dbg_sh).expect("copy sh as gdb");
    let script = format!(
        "\"{}\" -c 'printf \"%s\" \"$LD_PRELOAD\"'",
        dbg_sh.display()
    );

    for (label, preload) in [
        ("iso_first", format!("{iso_str}:{cmdtrace}")),
        ("cmdtrace_first", format!("{cmdtrace}:{iso_str}")),
        ("symlink_first", format!("{symlink_str}:{iso_str}")),
        ("iso_first_symlink", format!("{iso_str}:{symlink_str}")),
    ] {
        let out = run_bounded(
            Command::new("/bin/sh")
                .args(["-c", &script])
                .env("LD_PRELOAD", &preload)
                .env("AH_CMDTRACE_LOG", "0"),
            label,
        );
        assert!(
            out.status.success(),
            "{label} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let child_preload = String::from_utf8_lossy(&out.stdout);
        assert!(
            child_preload.contains(&iso_str),
            "({label}): co-loaded isolation shim must remain in debugger child LD_PRELOAD, got: {child_preload:?}"
        );
        assert!(
            !child_preload.contains(&cmdtrace) && !child_preload.contains(&symlink_str),
            "({label}) command-trace shim should be omitted from trace-only debugger child, got: {child_preload:?}"
        );
    }

    // Also test with the real `libagentharborfs_interpose_shim.so` when built beside the shim.
    let real_iso = Path::new(&cmdtrace)
        .parent()
        .map(|d| d.join("libagentharborfs_interpose_shim.so"));
    if let Some(real_iso) = real_iso.filter(|p| p.is_file()) {
        let real_iso_str = real_iso.display().to_string();
        eprintln!("[loaded-real-isolation-shim] {real_iso_str}");
        for (label, preload) in [
            ("real_iso_first", format!("{real_iso_str}:{cmdtrace}")),
            ("real_cmdtrace_first", format!("{cmdtrace}:{real_iso_str}")),
            (
                "real_symlink_first",
                format!("{symlink_str}:{real_iso_str}"),
            ),
        ] {
            let out = run_bounded(
                Command::new("/bin/sh")
                    .args(["-c", &script])
                    .env("LD_PRELOAD", &preload)
                    .env("AGENTHARBORFS_INTERPOSE_SOCKET", "/nonexistent/a8-iso.sock")
                    .env("AGENTHARBORFS_BRANCH_ID", "a8-real-iso")
                    .env("AH_CMDTRACE_LOG", "0"),
                label,
            );
            assert!(
                out.status.success(),
                "{label} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            let child_preload = String::from_utf8_lossy(&out.stdout);
            assert!(
                child_preload.split(':').any(|e| e == real_iso_str),
                "({label}): real isolation shim must remain in debugger child LD_PRELOAD, got: {child_preload:?}"
            );
            assert!(
                !child_preload.contains(&cmdtrace) && !child_preload.contains(&symlink_str),
                "({label}) command-trace shim should be omitted with real isolation shim, got: {child_preload:?}"
            );
        }
    } else if std::env::var_os("AH_REQUIRE_REAL_DEBUGGER_TESTS").is_some() {
        panic!("real libagentharborfs_interpose_shim.so missing beside {cmdtrace}");
    }
}

/// Compile a minimal C helper that invokes every hooked `exec*` and
/// `posix_spawn*`/`pidfd_spawn*` entry point on a `PTHREAD_STACK_MIN` (16 KiB)
/// thread targeting a debugger-named binary (`gdb`), covering both trace-only
/// debugger strip and child-armed `AH_SAFETY_EXEC_VETO=1`.
fn build_small_stack_debugger_helper(dir: &Path) -> PathBuf {
    let src = dir.join("small_stack_debugger.c");
    let out = dir.join("small_stack_debugger");
    std::fs::write(
        &src,
        r#"
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <pthread.h>
#include <spawn.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

typedef int (*pidfd_spawn_fn)(
    int *pidfd, const char *path,
    const posix_spawn_file_actions_t *file_actions,
    const posix_spawnattr_t *attrp,
    char *const argv[], char *const envp[]);

struct call_args {
    const char *entry;
    const char *dbg_path;
    const char *dbg_name;
    char *argv[4];
    char *envp[8];
    int dbg_fd;
};

static int run_spawn_like(struct call_args *a) {
    pid_t pid = 0;
    int rc = 0;
    if (strcmp(a->entry, "posix_spawn") == 0) {
        rc = posix_spawn(&pid, a->dbg_path, NULL, NULL, a->argv, a->envp);
    } else if (strcmp(a->entry, "posix_spawnp") == 0) {
        rc = posix_spawnp(&pid, a->dbg_name, NULL, NULL, a->argv, a->envp);
    } else if (strcmp(a->entry, "pidfd_spawn") == 0 || strcmp(a->entry, "pidfd_spawnp") == 0) {
        pidfd_spawn_fn fn = (pidfd_spawn_fn)dlsym(RTLD_DEFAULT, a->entry);
        if (fn == NULL) {
            fprintf(stderr, "SKIPPED: %s symbol unavailable\n", a->entry);
            return 77;
        }
        int pidfd = -1;
        const char *target = (strcmp(a->entry, "pidfd_spawn") == 0) ? a->dbg_path : a->dbg_name;
        rc = fn(&pidfd, target, NULL, NULL, a->argv, a->envp);
        if (rc == ENOSYS) {
            fprintf(stderr, "SKIPPED: %s returned ENOSYS\n", a->entry);
            return 77;
        }
        if (rc != 0) {
            fprintf(stderr, "%s failed: %d (%s)\n", a->entry, rc, strerror(rc));
            return 2;
        }
        siginfo_t info;
        memset(&info, 0, sizeof(info));
        int wrc = waitid(P_PIDFD, (id_t)pidfd, &info, WEXITED);
        close(pidfd);
        if (wrc != 0 || info.si_code != CLD_EXITED || info.si_status != 0) {
            fprintf(stderr, "%s waitid failed: wrc=%d code=%d status=%d\n",
                    a->entry, wrc, info.si_code, info.si_status);
            return 4;
        }
        return 0;
    }
    if (rc != 0) {
        fprintf(stderr, "%s failed: %d (%s)\n", a->entry, rc, strerror(rc));
        return 2;
    }
    int status = 0;
    if (waitpid(pid, &status, 0) < 0) {
        perror("waitpid");
        return 3;
    }
    if (!WIFEXITED(status) || WEXITSTATUS(status) != 0) {
        fprintf(stderr, "%s child status=0x%x\n", a->entry, status);
        return 4;
    }
    return 0;
}

static void *worker(void *arg) {
    struct call_args *a = (struct call_args *)arg;
    if (strcmp(a->entry, "posix_spawn") == 0
        || strcmp(a->entry, "posix_spawnp") == 0
        || strcmp(a->entry, "pidfd_spawn") == 0
        || strcmp(a->entry, "pidfd_spawnp") == 0) {
        return (void *)(intptr_t)run_spawn_like(a);
    }
    if (strcmp(a->entry, "execve") == 0) {
        execve(a->dbg_path, a->argv, a->envp);
    } else if (strcmp(a->entry, "execv") == 0) {
        execv(a->dbg_path, a->argv);
    } else if (strcmp(a->entry, "execvp") == 0) {
        execvp(a->dbg_name, a->argv);
    } else if (strcmp(a->entry, "execvpe") == 0) {
        execvpe(a->dbg_name, a->argv, a->envp);
    } else if (strcmp(a->entry, "execl") == 0) {
        execl(a->dbg_path, a->argv[0], a->argv[1], a->argv[2], (char *)NULL);
    } else if (strcmp(a->entry, "execlp") == 0) {
        execlp(a->dbg_name, a->argv[0], a->argv[1], a->argv[2], (char *)NULL);
    } else if (strcmp(a->entry, "execle") == 0) {
        execle(a->dbg_path, a->argv[0], a->argv[1], a->argv[2], (char *)NULL, a->envp);
    } else if (strcmp(a->entry, "execveat") == 0) {
        execveat(AT_FDCWD, a->dbg_path, a->argv, a->envp, 0);
    } else if (strcmp(a->entry, "fexecve") == 0) {
        fexecve(a->dbg_fd, a->argv, a->envp);
    }
    fprintf(stderr, "%s failed: errno=%d (%s)\n", a->entry, errno, strerror(errno));
    return (void *)(intptr_t)5;
}

static int run_small_stack(struct call_args *args) {
    long min_stack = sysconf(_SC_THREAD_STACK_MIN);
    size_t stack_sz = 16384;
    if (min_stack > 0 && (size_t)min_stack > stack_sz) {
        stack_sz = (size_t)min_stack;
    }
    pthread_attr_t attr;
    if (pthread_attr_init(&attr) != 0) {
        return 10;
    }
    if (pthread_attr_setstacksize(&attr, stack_sz) != 0) {
        pthread_attr_destroy(&attr);
        return 11;
    }
    pthread_t th;
    int rc = pthread_create(&th, &attr, worker, args);
    pthread_attr_destroy(&attr);
    if (rc != 0) {
        return 12;
    }
    void *ret = NULL;
    if (pthread_join(th, &ret) != 0) {
        return 13;
    }
    return (int)(intptr_t)ret;
}

int main(int argc, char **argv) {
    if (argc != 7) {
        fprintf(stderr, "usage: %s <entry> <strip|child_veto> <dbg_dir> <dbg_name> <out_file> <ld_preload>\n", argv[0]);
        return 64;
    }
    const char *entry = argv[1];
    int child_veto = (strcmp(argv[2], "child_veto") == 0) ? 1 : 0;
    const char *dbg_dir = argv[3];
    const char *dbg_name = argv[4];
    const char *out_file = argv[5];
    const char *ld_preload = argv[6];

    static char dbg_path[1024];
    static char path_env[1280];
    static char out_env[1024];
    static char preload_env[2048];
    snprintf(dbg_path, sizeof(dbg_path), "%s/%s", dbg_dir, dbg_name);
    snprintf(path_env, sizeof(path_env), "PATH=%s:/usr/bin:/bin", dbg_dir);
    snprintf(out_env, sizeof(out_env), "OUT_FILE=%s", out_file);
    snprintf(preload_env, sizeof(preload_env), "LD_PRELOAD=%s", ld_preload);

    setenv("PATH", path_env + 5, 1);
    setenv("OUT_FILE", out_file, 1);
    setenv("LD_PRELOAD", ld_preload, 1);
    setenv("AH_CMDTRACE_LOG", "0", 1);
    if (child_veto) {
        setenv("AH_SAFETY_EXEC_VETO", "1", 1);
    } else {
        unsetenv("AH_SAFETY_EXEC_VETO");
    }

    struct call_args args;
    memset(&args, 0, sizeof(args));
    args.entry = entry;
    args.dbg_path = dbg_path;
    args.dbg_name = dbg_name;
    args.argv[0] = (char *)dbg_path;
    args.argv[1] = "-c";
    args.argv[2] = "printf '%s' \"$LD_PRELOAD\" > \"$OUT_FILE\"";
    args.argv[3] = NULL;

    int i = 0;
    args.envp[i++] = path_env;
    args.envp[i++] = out_env;
    args.envp[i++] = preload_env;
    args.envp[i++] = "AH_CMDTRACE_LOG=0";
    if (child_veto) {
        args.envp[i++] = "AH_SAFETY_EXEC_VETO=1";
    }
    args.envp[i] = NULL;

    args.dbg_fd = -1;
    if (strcmp(entry, "fexecve") == 0) {
        args.dbg_fd = open(dbg_path, O_RDONLY | O_CLOEXEC);
        if (args.dbg_fd < 0) {
            perror("open dbg_path");
            return 14;
        }
    }

    int is_spawn = (strcmp(entry, "posix_spawn") == 0
        || strcmp(entry, "posix_spawnp") == 0
        || strcmp(entry, "pidfd_spawn") == 0
        || strcmp(entry, "pidfd_spawnp") == 0);
    if (is_spawn) {
        return run_small_stack(&args);
    }

    pid_t pid = fork();
    if (pid < 0) {
        return 15;
    }
    if (pid == 0) {
        _exit(run_small_stack(&args));
    }
    int status = 0;
    if (waitpid(pid, &status, 0) < 0) {
        return 16;
    }
    if (!WIFEXITED(status)) {
        return 128 + (WIFSIGNALED(status) ? WTERMSIG(status) : 1);
    }
    return WEXITSTATUS(status);
}
"#,
    )
    .expect("write small-stack debugger helper C source");

    let cc = find_in_path("cc")
        .or_else(|| find_in_path("gcc"))
        .or_else(|| find_in_path("clang"))
        .expect("C compiler in PATH");
    let compile = run_bounded(
        Command::new(cc)
            .args(["-O2", "-o"])
            .arg(&out)
            .arg(&src)
            .args(["-ldl", "-lpthread"]),
        "compile small-stack debugger helper",
    );
    assert!(
        compile.status.success(),
        "failed to compile small-stack debugger helper: {}",
        String::from_utf8_lossy(&compile.stderr)
    );
    out
}

/// § 10a: launching a debugger target path from a `PTHREAD_STACK_MIN`
/// (16 KiB) thread must not overflow the thread stack on any hooked `exec*` or
/// `posix_spawn*`/`pidfd_spawn*` entry point, preserving co-loaded isolation
/// shims on the trace-only debugger-strip path and keeping the command-trace
/// shim hooked when the child environment arms `AH_SAFETY_EXEC_VETO=1`.
#[test]
fn small_stack_thread_debugger_strip_and_child_veto_do_not_overflow() {
    let dir = tempfile::Builder::new().prefix("a8-small-stack").tempdir().expect("temp dir");
    let iso = build_isolation_shim_fixture(dir.path());
    let helper = build_small_stack_debugger_helper(dir.path());
    let cmdtrace = shim();
    let iso_str = iso.display().to_string();
    let preload = format!("{iso_str}:{cmdtrace}");
    let require_all = std::env::var_os("AH_REQUIRE_REAL_DEBUGGER_TESTS").is_some();

    eprintln!("[small-stack-debugger] preloaded shim: {cmdtrace}");

    let sh_path = std::fs::canonicalize("/bin/sh").expect("canonical /bin/sh");
    let dbg_sh = dir.path().join("gdb");
    std::fs::copy(&sh_path, &dbg_sh).expect("copy sh as gdb");

    let entries = [
        "posix_spawn",
        "posix_spawnp",
        "pidfd_spawn",
        "pidfd_spawnp",
        "execve",
        "execv",
        "execvp",
        "execvpe",
        "execl",
        "execlp",
        "execle",
        "execveat",
        "fexecve",
    ];
    let mut executed_arms = 0usize;
    let mut skipped_arms = 0usize;

    for entry in entries {
        for mode in ["strip", "child_veto"] {
            let out_file = dir.path().join(format!("{entry}_{mode}.txt"));
            let run = run_bounded(
                Command::new(&helper)
                    .arg(entry)
                    .arg(mode)
                    .arg(dir.path())
                    .arg("gdb")
                    .arg(&out_file)
                    .arg(&preload)
                    .env("LD_PRELOAD", &preload)
                    .env("AH_CMDTRACE_LOG", "0"),
                &format!("small-stack debugger {entry} ({mode})"),
            );
            if run.status.code() == Some(77) {
                skipped_arms += 1;
                eprintln!(
                    "SKIPPED small-stack debugger {entry} ({mode}): {}",
                    String::from_utf8_lossy(&run.stderr).trim()
                );
                assert!(
                    !require_all,
                    "AH_REQUIRE_REAL_DEBUGGER_TESTS=1 forbids skipped arm {entry} ({mode})"
                );
                continue;
            }
            assert!(
                run.status.success(),
                "small-stack debugger {entry} ({mode}) failed (status={:?}): stderr={}",
                run.status,
                String::from_utf8_lossy(&run.stderr)
            );
            let child_preload = std::fs::read_to_string(&out_file)
                .unwrap_or_else(|e| panic!("read {entry}/{mode} output: {e}"));
            assert!(
                child_preload.contains(&iso_str),
                "isolation shim must survive small-stack debugger {entry} ({mode}), got: {child_preload:?}"
            );
            if mode == "child_veto" {
                assert!(
                    child_preload.contains(&cmdtrace),
                    "§ 10a: child-armed veto must keep command-trace shim on {entry}, got: {child_preload:?}"
                );
            } else if entry != "fexecve" {
                // `fexecve` resolves through `/proc/self/fd/N` (no debugger basename
                // in the parent's target path), so parent-side strip does not apply;
                // the child's own ctor strips on `/proc/self/exe` -> `gdb`.
                assert!(
                    !child_preload.contains(&cmdtrace),
                    "§ 10a: trace-only debugger strip must remove command-trace shim on {entry}, got: {child_preload:?}"
                );
            }
            executed_arms += 1;
        }
    }
    eprintln!(
        "[small-stack-debugger] executed={executed_arms} skipped={skipped_arms} (shim={cmdtrace})"
    );
    assert!(
        executed_arms >= 22,
        "expected at least 22 executed small-stack debugger arms, got {executed_arms}"
    );
}

/// § 10a: when the parent session has `AH_SAFETY_EXEC_VETO=1` armed
/// and spawns a debugger-named target with `LD_PRELOAD` cleared, BOTH the
/// command-trace shim AND every co-loaded isolation shim remain propagated.
/// Compile a minimal C shared library that registers itself in
/// `stackable-hooks`'s shared `__STACKABLE_PROPAGATION_REGISTRY` with
/// `enabled = true` and installs NO `execve` hook of its own. Used to verify
/// that an armed command-trace shim propagates all enabled registered
/// libraries (never narrowing to own-only) when spawning a debugger target.
fn build_registered_sibling_fixture(dir: &Path) -> PathBuf {
    let c_src = dir.join("registered_sibling.c");
    let so_path = dir.join("libmock_registered_sibling.so");
    std::fs::write(
        &c_src,
        r#"
#define _GNU_SOURCE
#include <dlfcn.h>
#include <pthread.h>
#include <stdbool.h>
#include <stddef.h>

struct PropagationNode {
    struct PropagationNode *next;
    const char *library_path;
    bool enabled;
};

struct PropagationRegistry {
    pthread_mutex_t lock;
    struct PropagationNode *head;
};

static struct PropagationNode g_sibling_node = { NULL, NULL, true };

__attribute__((constructor))
static void register_sibling(void) {
    struct PropagationRegistry *reg =
        (struct PropagationRegistry *)dlsym(RTLD_DEFAULT, "__STACKABLE_PROPAGATION_REGISTRY");
    if (!reg) return;
    Dl_info info;
    if (dladdr(&g_sibling_node, &info) == 0 || !info.dli_fname) return;
    pthread_mutex_lock(&reg->lock);
    g_sibling_node.library_path = info.dli_fname;
    g_sibling_node.enabled = true;
    g_sibling_node.next = reg->head;
    reg->head = &g_sibling_node;
    pthread_mutex_unlock(&reg->lock);
}
"#,
    )
    .expect("write registered sibling C source");

    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());
    let status = Command::new(&cc)
        .args(["-shared", "-fPIC", "-O2", "-o"])
        .arg(&so_path)
        .arg(&c_src)
        .arg("-ldl")
        .arg("-lpthread")
        .status()
        .expect("invoke C compiler for registered sibling");
    assert!(
        status.success(),
        "failed to compile registered sibling fixture"
    );
    so_path
}

#[test]
fn armed_parent_spawning_debugger_keeps_both_shims_when_preload_cleared() {
    let dir = tempfile::Builder::new().prefix("armed-dbg-both").tempdir().expect("temp dir");
    let iso = build_isolation_shim_fixture(dir.path());
    let sibling = build_registered_sibling_fixture(dir.path());
    let cmdtrace = shim();
    let iso_str = iso.display().to_string();
    let sibling_str = sibling.display().to_string();
    // Put cmdtrace FIRST so its propagation hook resolves the shared registry
    // and drives child environment rebuilding; clear BOTH LD_PRELOAD and
    // AH_SAFETY_EXEC_VETO in the child env so the armed parent's latched
    // policy alone must keep every enabled registered library propagated.
    let preload = format!("{cmdtrace}:{sibling_str}:{iso_str}");

    let sh_path = std::fs::canonicalize("/bin/sh").expect("canonical /bin/sh");
    let dbg_sh = dir.path().join("gdb");
    std::fs::copy(&sh_path, &dbg_sh).expect("copy sh as gdb");

    let script = format!(
        "env -u LD_PRELOAD -u AH_SAFETY_EXEC_VETO \"{}\" -c 'printf \"%s\" \"$LD_PRELOAD\"'",
        dbg_sh.display()
    );
    let out = run_bounded(
        Command::new("/bin/sh")
            .args(["-c", &script])
            .env("LD_PRELOAD", &preload)
            .env("AH_SAFETY_EXEC_VETO", "1")
            .env("AH_CMDTRACE_LOG", "0"),
        "armed parent spawning debugger with cleared LD_PRELOAD and AH_SAFETY_EXEC_VETO",
    );
    assert!(
        out.status.success(),
        "shell failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let child_preload = String::from_utf8_lossy(&out.stdout);
    assert!(
        child_preload.contains(&cmdtrace),
        "armed parent spawning debugger must keep command-trace shim, got: {child_preload:?}"
    );
    assert!(
        child_preload.contains(&sibling_str),
        "armed parent spawning debugger must propagate all enabled registered sibling libraries (not own-only), got: {child_preload:?}"
    );
    assert!(
        child_preload.contains(&iso_str),
        "armed parent spawning debugger must keep co-loaded isolation shim, got: {child_preload:?}"
    );
}

/// § 10a: when a trace-only parent launches a debugger-named child whose
/// child environment arms `AH_SAFETY_EXEC_VETO=1`, the parent MUST NOT strip
/// the command-trace shim; the veto-armed child stays hooked and fails closed.
#[test]
fn trace_only_parent_does_not_strip_shim_when_child_env_arms_exec_veto() {
    let dir = tempfile::Builder::new().prefix("child-armed-veto").tempdir().expect("temp dir");
    let canary = dir.path().join("canary.txt");
    std::fs::write(&canary, "intact").expect("write canary");

    let sh_path = std::fs::canonicalize("/bin/sh").expect("canonical /bin/sh");
    let dbg_sh = dir.path().join("gdb");
    std::fs::copy(&sh_path, &dbg_sh).expect("copy sh as gdb");

    let dead_veto_socket = dir.path().join("missing-veto.sock");
    let rm_bin = find_in_path("rm").expect("rm in PATH");
    let child_cmd = format!("\"{}\" -f \"{}\"", rm_bin.display(), canary.display());
    let parent_script = format!(
        "AH_SAFETY_EXEC_VETO=1 AH_SAFETY_EXEC_VETO_SOCKET=\"{}\" AH_SAFETY_EXEC_VETO_TIMEOUT_MS=500 AH_SESSION_ID=test-child-armed-veto \"{}\" -c '{}'",
        dead_veto_socket.display(),
        dbg_sh.display(),
        child_cmd
    );

    // Note: parent shell itself has NO AH_SAFETY_EXEC_VETO set (trace-only parent).
    let out = run_bounded(
        Command::new("/bin/sh")
            .args(["-c", &parent_script])
            .env("AH_CMDTRACE_LOG", "0")
            .env("LD_PRELOAD", shim()),
        "trace-only parent arming veto in debugger child",
    );
    assert!(
        !out.status.success(),
        "child with AH_SAFETY_EXEC_VETO=1 in env must remain hooked and fail closed"
    );
    assert!(
        canary.exists(),
        "canary was deleted — child-armed exec veto must not be stripped"
    );
}

/// Negative control (§ 8): in a veto-armed session, neither naming
/// an executable `rr` nor setting `RUNNING_UNDER_RR=1` alters the exec-time veto.
#[test]
fn veto_armed_session_refuses_spoofed_rr_and_running_under_rr() {
    let dir = tempfile::Builder::new().prefix("veto-spoof-rr").tempdir().expect("temp dir");
    let canary = dir.path().join("canary.txt");
    std::fs::write(&canary, "intact").expect("write canary");

    let sh_path = std::fs::canonicalize("/bin/sh").expect("canonical /bin/sh");
    let spoofed_rr = dir.path().join("rr");
    std::fs::copy(&sh_path, &spoofed_rr).expect("copy sh as rr");

    let dead_veto_socket = dir.path().join("missing-veto.sock");
    let rm_bin = find_in_path("rm").expect("rm in PATH");
    let script = format!("\"{}\" -f \"{}\"", rm_bin.display(), canary.display());
    let out = run_bounded(
        Command::new(&spoofed_rr)
            .args(["-c", &script])
            .env("AH_SAFETY_EXEC_VETO", "1")
            .env("AH_SAFETY_EXEC_VETO_SOCKET", &dead_veto_socket)
            .env("AH_SAFETY_EXEC_VETO_TIMEOUT_MS", "500")
            .env("AH_SESSION_ID", "test-veto-spoof")
            .env("RUNNING_UNDER_RR", "1")
            .env("AH_CMDTRACE_LOG", "0")
            .env("LD_PRELOAD", shim()),
        "spoofed rr under armed veto",
    );
    assert!(
        !out.status.success(),
        "debugger-named binary under armed veto must fail closed"
    );
    assert!(
        canary.exists(),
        "canary must remain intact under armed veto"
    );
}
