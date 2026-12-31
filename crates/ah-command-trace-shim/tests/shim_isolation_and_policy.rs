// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Preload isolation and policy invariant tests for `ah-command-trace-shim`:
//!
//! 1. Stripping or hiding the command-trace shim removes ONLY the command-trace
//!    shim itself; co-loaded isolation shims remain in `LD_PRELOAD`.
//! 2. Untrusted child environment variables (such as `RUNNING_UNDER_RR=1`) do
//!    not alter tracing or shim enforcement.

#![cfg(all(target_os = "linux", target_env = "gnu"))]

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ah_command_trace_proto::Request;
use ah_command_trace_server::test_utils::TestServer;

const CASE_LIMIT: Duration = Duration::from_secs(30);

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

/// Compile a minimal C shared library that registers an enabled non-strippable
/// propagation node in the shared `__STACKABLE_PROPAGATION_REGISTRY`, modeling
/// a co-loaded isolation shim.
fn build_isolation_shim_fixture(dir: &Path) -> PathBuf {
    let src = dir.join("isolation_fixture.c");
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

/// removing the command-trace shim for a child must keep any
/// co-loaded isolation shim intact in `LD_PRELOAD` and propagate it even if
/// the child clears `LD_PRELOAD`.
#[test]
fn shim_leave_marker_preserves_co_loaded_isolation_shim() {
    let dir = tempfile::Builder::new().prefix("shim-iso").tempdir().expect("temp dir");
    let iso = build_isolation_shim_fixture(dir.path());
    let cmdtrace = shim();
    let preload = format!("{}:{cmdtrace}", iso.display());

    // Case 1: child carries leave marker with inherited LD_PRELOAD.
    let out = run_bounded(
        Command::new("/bin/sh")
            .args([
                "-c",
                "AH_CMDTRACE_DISABLE_AUTO_PROPAGATION=1 /bin/sh -c 'printf \"%s\" \"$LD_PRELOAD\"'",
            ])
            .env("LD_PRELOAD", &preload)
            .env("AH_CMDTRACE_LOG", "0"),
        "leave marker with co-loaded isolation shim",
    );
    assert!(
        out.status.success(),
        "shell failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let child_preload = String::from_utf8_lossy(&out.stdout);
    let iso_str = iso.display().to_string();
    assert!(
        child_preload.contains(&iso_str),
        "co-loaded isolation shim must survive in child LD_PRELOAD, got: {child_preload:?}"
    );
    assert!(
        !child_preload.contains(&cmdtrace),
        "command-trace shim should be omitted from child LD_PRELOAD, got: {child_preload:?}"
    );

    // Case 2: child carries leave marker AND clears LD_PRELOAD; isolation shim still propagates.
    let scrubbed_out = run_bounded(
        Command::new("/bin/sh")
            .args([
                "-c",
                "unset LD_PRELOAD; AH_CMDTRACE_DISABLE_AUTO_PROPAGATION=1 /bin/sh -c 'printf \"%s\" \"$LD_PRELOAD\"'",
            ])
            .env("LD_PRELOAD", &preload)
            .env("AH_CMDTRACE_LOG", "0"),
        "leave marker with unset LD_PRELOAD and co-loaded isolation shim",
    );
    assert!(
        scrubbed_out.status.success(),
        "scrubbed shell failed: {}",
        String::from_utf8_lossy(&scrubbed_out.stderr)
    );
    let scrubbed_preload = String::from_utf8_lossy(&scrubbed_out.stdout);
    assert!(
        scrubbed_preload.contains(&iso_str),
        "isolation shim must propagate even when child clears LD_PRELOAD, got: {scrubbed_preload:?}"
    );
    assert!(
        !scrubbed_preload.contains(&cmdtrace),
        "command-trace shim should be omitted from scrubbed child, got: {scrubbed_preload:?}"
    );

    // Case 3: hide-preload env removes only the command-trace shim, never the isolation shim.
    let printenv_bin = find_in_path("printenv").expect("printenv binary in PATH");
    let hide_out = run_bounded(
        Command::new(&printenv_bin)
            .arg("LD_PRELOAD")
            .env("LD_PRELOAD", &preload)
            .env("AH_CMDTRACE_HIDE_PRELOAD_ENV", "1")
            .env("AH_CMDTRACE_LOG", "0"),
        "hide preload env with co-loaded isolation shim",
    );
    assert!(
        hide_out.status.success(),
        "hide-preload printenv failed: {}",
        String::from_utf8_lossy(&hide_out.stderr)
    );
    let hidden_preload = String::from_utf8_lossy(&hide_out.stdout).trim().to_string();
    assert!(
        hidden_preload.contains(&iso_str),
        "hide-preload must retain co-loaded isolation shim, got: {hidden_preload:?}"
    );
    assert!(
        !hidden_preload.contains(&cmdtrace),
        "hide-preload must remove command-trace shim, got: {hidden_preload:?}"
    );
}

/// an untrusted child environment variable (`RUNNING_UNDER_RR=1`)
/// must not alter command tracing or shim hooks.
#[test]
fn shim_running_under_rr_env_does_not_disable_tracing() {
    let dir = tempfile::Builder::new().prefix("shim-env").tempdir().expect("temp dir");
    let socket = dir.path().join("rec.sock");
    let server = start_recorder(&socket);

    let payload = dir.path().join("canary.txt");
    std::fs::write(&payload, "shim-trace-canary\n").expect("write canary");
    let cat_bin = find_in_path("cat").expect("cat binary in PATH");
    let script = format!(
        "RUNNING_UNDER_RR=1 \"{}\" \"{}\"",
        cat_bin.display(),
        payload.display()
    );

    let out = run_bounded(
        Command::new("/bin/sh")
            .args(["-c", &script])
            .env("AH_CMDTRACE_SOCKET", &socket)
            .env("AH_CMDTRACE_LOG", "0")
            .env("RUNNING_UNDER_RR", "1")
            .env("LD_PRELOAD", shim()),
        "command with RUNNING_UNDER_RR=1",
    );
    assert!(
        out.status.success(),
        "command failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "shim-trace-canary"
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
                    if String::from_utf8_lossy(&chunk.data).contains("shim-trace-canary")
            )
        });
        if saw_start && saw_chunk {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        saw_start,
        "RUNNING_UNDER_RR=1 must not suppress CommandStart"
    );
    assert!(
        saw_chunk,
        "RUNNING_UNDER_RR=1 must not suppress CommandChunk"
    );
}

/// Compile a minimal C binary that exercises EVERY hooked `exec*` and
/// `posix_spawn*`/`pidfd_spawn*` entry point from a `pthread` created at
/// `PTHREAD_STACK_MIN` (`16 KiB` on x86_64 glibc), proving that propagation
/// and own-shim stripping stay well within a minimal thread stack budget.
fn build_small_stack_spawn_helper(dir: &Path) -> PathBuf {
    let src = dir.join("small_stack_spawn.c");
    let out = dir.join("small_stack_spawn");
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
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

typedef int (*pidfd_spawn_fn)(
    int *pidfd, const char *path,
    const posix_spawn_file_actions_t *file_actions,
    const posix_spawnattr_t *attrp,
    char *const argv[], char *const envp[]);
typedef int (*close_range_fn)(unsigned int first, unsigned int last, int flags);
typedef void (*closefrom_fn)(int lowfd);

struct call_args {
    const char *entry;
    char *argv[4];
    char *envp[7];
    int sh_fd;
};

static int run_fork_or_close_like(struct call_args *a) {
    if (strcmp(a->entry, "fork") == 0) {
        pid_t pid = fork();
        if (pid < 0) {
            perror("fork");
            return 2;
        }
        if (pid == 0) {
            _exit(0);
        }
        int status = 0;
        if (waitpid(pid, &status, 0) != pid || !WIFEXITED(status) || WEXITSTATUS(status) != 0) {
            fprintf(stderr, "fork child wait failed: status=0x%x\n", status);
            return 4;
        }
        return 0;
    }
    if (strcmp(a->entry, "close_range") == 0) {
        close_range_fn fn = (close_range_fn)dlsym(RTLD_DEFAULT, "close_range");
        if (fn == NULL) {
            fprintf(stderr, "SKIPPED: close_range unavailable\n");
            return 77;
        }
        int pfd[2] = {-1, -1};
        if (pipe(pfd) != 0) {
            perror("pipe");
            return 2;
        }
        int target_fd = dup2(pfd[0], 110);
        close(pfd[0]);
        close(pfd[1]);
        if (target_fd < 0) {
            perror("dup2");
            return 2;
        }
        int rc = fn(110, 120, 0);
        if (rc != 0 && errno == ENOSYS) {
            close(target_fd);
            fprintf(stderr, "SKIPPED: close_range returned ENOSYS\n");
            return 77;
        }
        if (rc != 0) {
            fprintf(stderr, "close_range failed: errno=%d (%s)\n", errno, strerror(errno));
            return 2;
        }
        if (fcntl(110, F_GETFD) != -1 || errno != EBADF) {
            fprintf(stderr, "close_range did not close fd 110\n");
            return 4;
        }
        return 0;
    }
    if (strcmp(a->entry, "closefrom") == 0) {
        closefrom_fn fn = (closefrom_fn)dlsym(RTLD_DEFAULT, "closefrom");
        if (fn == NULL) {
            fprintf(stderr, "SKIPPED: closefrom unavailable\n");
            return 77;
        }
        int pfd[2] = {-1, -1};
        if (pipe(pfd) != 0) {
            perror("pipe");
            return 2;
        }
        int target_fd = dup2(pfd[0], 115);
        close(pfd[0]);
        close(pfd[1]);
        if (target_fd < 0) {
            perror("dup2");
            return 2;
        }
        fn(110);
        if (fcntl(115, F_GETFD) != -1 || errno != EBADF) {
            fprintf(stderr, "closefrom did not close fd 115\n");
            return 4;
        }
        return 0;
    }
    return 64;
}

static int run_spawn_like(struct call_args *a) {
    pid_t pid = 0;
    int rc = 0;
    if (strcmp(a->entry, "posix_spawn") == 0) {
        rc = posix_spawn(&pid, "/bin/sh", NULL, NULL, a->argv, a->envp);
    } else if (strcmp(a->entry, "posix_spawnp") == 0) {
        rc = posix_spawnp(&pid, "sh", NULL, NULL, a->argv, a->envp);
    } else if (strcmp(a->entry, "pidfd_spawn") == 0 || strcmp(a->entry, "pidfd_spawnp") == 0) {
        pidfd_spawn_fn fn = (pidfd_spawn_fn)dlsym(RTLD_DEFAULT, a->entry);
        if (fn == NULL) {
            fprintf(stderr, "SKIPPED: %s symbol unavailable\n", a->entry);
            return 77;
        }
        int pidfd = -1;
        const char *target = (strcmp(a->entry, "pidfd_spawn") == 0) ? "/bin/sh" : "sh";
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
    if (strcmp(a->entry, "fork") == 0
        || strcmp(a->entry, "close_range") == 0
        || strcmp(a->entry, "closefrom") == 0) {
        return (void *)(intptr_t)run_fork_or_close_like(a);
    }
    if (strcmp(a->entry, "posix_spawn") == 0
        || strcmp(a->entry, "posix_spawnp") == 0
        || strcmp(a->entry, "pidfd_spawn") == 0
        || strcmp(a->entry, "pidfd_spawnp") == 0) {
        return (void *)(intptr_t)run_spawn_like(a);
    }

    /* Exec-family calls run directly inside this minimal-stack pthread (in a forked child). */
    if (strcmp(a->entry, "execve") == 0) {
        execve("/bin/sh", a->argv, a->envp);
    } else if (strcmp(a->entry, "execv") == 0) {
        execv("/bin/sh", a->argv);
    } else if (strcmp(a->entry, "execvp") == 0) {
        execvp("sh", a->argv);
    } else if (strcmp(a->entry, "execvpe") == 0) {
        execvpe("sh", a->argv, a->envp);
    } else if (strcmp(a->entry, "execl") == 0) {
        execl("/bin/sh", a->argv[0], a->argv[1], a->argv[2], (char *)NULL);
    } else if (strcmp(a->entry, "execlp") == 0) {
        execlp("sh", a->argv[0], a->argv[1], a->argv[2], (char *)NULL);
    } else if (strcmp(a->entry, "execle") == 0) {
        execle("/bin/sh", a->argv[0], a->argv[1], a->argv[2], (char *)NULL, a->envp);
    } else if (strcmp(a->entry, "execveat") == 0) {
        execveat(AT_FDCWD, "/bin/sh", a->argv, a->envp, 0);
    } else if (strcmp(a->entry, "fexecve") == 0) {
        fexecve(a->sh_fd, a->argv, a->envp);
    }
    fprintf(stderr, "%s failed: errno=%d (%s)\n", a->entry, errno, strerror(errno));
    return (void *)(intptr_t)5;
}

static size_t minimal_thread_stack_size(void) {
    long min_stack = sysconf(_SC_THREAD_STACK_MIN);
    size_t stack_sz = 16384;
    if (min_stack > 0 && (size_t)min_stack > stack_sz) {
        stack_sz = (size_t)min_stack;
    }
    return stack_sz;
}

static int run_in_small_stack_thread(struct call_args *args) {
    size_t stack_sz = minimal_thread_stack_size();
    pthread_attr_t attr;
    if (pthread_attr_init(&attr) != 0) {
        perror("pthread_attr_init");
        return 10;
    }
    if (pthread_attr_setstacksize(&attr, stack_sz) != 0) {
        perror("pthread_attr_setstacksize");
        pthread_attr_destroy(&attr);
        return 11;
    }
    pthread_t th;
    int rc = pthread_create(&th, &attr, worker, args);
    pthread_attr_destroy(&attr);
    if (rc != 0) {
        fprintf(stderr, "pthread_create(stack=%zu) failed: %d (%s)\n", stack_sz, rc, strerror(rc));
        return 12;
    }
    void *ret = NULL;
    if (pthread_join(th, &ret) != 0) {
        perror("pthread_join");
        return 13;
    }
    return (int)(intptr_t)ret;
}

int main(int argc, char **argv) {
    if (argc != 5) {
        fprintf(stderr, "usage: %s <entry> <mode> <out_file> <ld_preload>\n", argv[0]);
        return 64;
    }
    const char *entry = argv[1];
    const char *mode = argv[2];
    const char *out_file = argv[3];
    const char *ld_preload = argv[4];

    static char out_env[1024];
    static char preload_env[2048];
    snprintf(out_env, sizeof(out_env), "OUT_FILE=%s", out_file);
    snprintf(preload_env, sizeof(preload_env), "LD_PRELOAD=%s", ld_preload);

    int leave = (strcmp(mode, "leave") == 0 || strcmp(mode, "empty_preload_leave") == 0);
    int clear_preload = (strcmp(mode, "empty_preload_leave") == 0);

    /* Configure process environ for execv/execvp/execl/execlp which inherit environ. */
    setenv("PATH", "/usr/bin:/bin", 1);
    setenv("OUT_FILE", out_file, 1);
    setenv("AH_CMDTRACE_LOG", "0", 1);
    if (clear_preload) {
        unsetenv("LD_PRELOAD");
    } else {
        setenv("LD_PRELOAD", ld_preload, 1);
    }
    if (leave) {
        setenv("AH_CMDTRACE_DISABLE_AUTO_PROPAGATION", "1", 1);
    }

    struct call_args args;
    memset(&args, 0, sizeof(args));
    args.entry = entry;
    args.argv[0] = "/bin/sh";
    args.argv[1] = "-c";
    args.argv[2] = "printf '%s' \"$LD_PRELOAD\" > \"$OUT_FILE\"";
    args.argv[3] = NULL;

    int i = 0;
    args.envp[i++] = "PATH=/usr/bin:/bin";
    args.envp[i++] = out_env;
    if (!clear_preload) {
        args.envp[i++] = preload_env;
    }
    args.envp[i++] = "AH_CMDTRACE_LOG=0";
    if (leave) {
        args.envp[i++] = "AH_CMDTRACE_DISABLE_AUTO_PROPAGATION=1";
    }
    args.envp[i] = NULL;

    args.sh_fd = -1;
    if (strcmp(entry, "fexecve") == 0) {
        args.sh_fd = open("/bin/sh", O_RDONLY | O_CLOEXEC);
        if (args.sh_fd < 0) {
            perror("open /bin/sh");
            return 14;
        }
    }

    int is_in_process = (strcmp(entry, "posix_spawn") == 0
        || strcmp(entry, "posix_spawnp") == 0
        || strcmp(entry, "pidfd_spawn") == 0
        || strcmp(entry, "pidfd_spawnp") == 0
        || strcmp(entry, "fork") == 0
        || strcmp(entry, "close_range") == 0);

    if (is_in_process) {
        return run_in_small_stack_thread(&args);
    }

    /* Fork while single-threaded, then create the PTHREAD_STACK_MIN thread in the child. */
    pid_t pid = fork();
    if (pid < 0) {
        perror("fork");
        return 15;
    }
    if (pid == 0) {
        int rc = run_in_small_stack_thread(&args);
        _exit(rc);
    }
    int status = 0;
    if (waitpid(pid, &status, 0) < 0) {
        perror("waitpid");
        return 16;
    }
    if (!WIFEXITED(status)) {
        fprintf(stderr, "%s child terminated abnormally: status=0x%x (sig=%d)\n",
                entry, status, WIFSIGNALED(status) ? WTERMSIG(status) : 0);
        return 128 + (WIFSIGNALED(status) ? WTERMSIG(status) : 1);
    }
    return WEXITSTATUS(status);
}
"#,
    )
    .expect("write small-stack helper C source");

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
        "compile small-stack spawn helper",
    );
    assert!(
        compile.status.success(),
        "failed to compile small-stack helper: {}",
        String::from_utf8_lossy(&compile.stderr)
    );
    out
}

/// every hooked `exec*`, `posix_spawn*`/`pidfd_spawn*`, `fork`,
/// `close_range`, and `closefrom` entry point must succeed from a
/// `PTHREAD_STACK_MIN` (16 KiB) thread across all propagation and own-shim
/// strip paths without overflowing the thread stack.
#[test]
fn shim_small_stack_thread_exec_does_not_overflow() {
    let dir = tempfile::Builder::new().prefix("shim-stack").tempdir().expect("temp dir");
    let iso = build_isolation_shim_fixture(dir.path());
    let helper = build_small_stack_spawn_helper(dir.path());
    let cmdtrace = shim();
    let preload = format!("{}:{cmdtrace}", iso.display());
    let iso_str = iso.display().to_string();
    let require_all = std::env::var_os("AH_REQUIRE_REAL_DEBUGGER_TESTS").is_some();

    eprintln!("[small-stack-shim] preloaded shim: {cmdtrace}");

    let exec_entries = [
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

    for entry in exec_entries {
        for mode in ["leave", "empty_preload_leave", "own_disabled", "propagate"] {
            let out_file = dir.path().join(format!("{entry}_{mode}.txt"));
            let mut cmd = Command::new(&helper);
            cmd.arg(entry)
                .arg(mode)
                .arg(&out_file)
                .arg(&preload)
                .env("LD_PRELOAD", &preload)
                .env("AH_CMDTRACE_LOG", "0");
            if mode == "own_disabled" {
                cmd.env("AH_CMDTRACE_DISABLE_AUTO_PROPAGATION", "1");
            }
            let run = run_bounded(&mut cmd, &format!("small-stack {entry} ({mode})"));
            if run.status.code() == Some(77) {
                skipped_arms += 1;
                eprintln!(
                    "SKIPPED small-stack {entry} ({mode}): {}",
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
                "small-stack {entry} ({mode}) failed (status={:?}): stderr={}",
                run.status,
                String::from_utf8_lossy(&run.stderr)
            );
            let child_preload = std::fs::read_to_string(&out_file)
                .unwrap_or_else(|e| panic!("read {entry}/{mode} output: {e}"));
            assert!(
                child_preload.contains(&iso_str),
                "isolation shim must survive small-stack {entry} ({mode}), got: {child_preload:?}"
            );
            if mode == "propagate" {
                assert!(
                    child_preload.contains(&cmdtrace),
                    "command-trace shim must propagate on small-stack {entry} ({mode}), got: {child_preload:?}"
                );
            } else {
                assert!(
                    !child_preload.contains(&cmdtrace),
                    "command-trace shim must be stripped on small-stack {entry} ({mode}), got: {child_preload:?}"
                );
            }
            executed_arms += 1;
        }
    }

    // Also exercise `fork`, `close_range`, and `closefrom` on PTHREAD_STACK_MIN.
    for entry in ["fork", "close_range", "closefrom"] {
        let out_file = dir.path().join(format!("{entry}_unused.txt"));
        let run = run_bounded(
            Command::new(&helper)
                .arg(entry)
                .arg("propagate")
                .arg(&out_file)
                .arg(&preload)
                .env("LD_PRELOAD", &preload)
                .env("AH_CMDTRACE_LOG", "0"),
            &format!("small-stack {entry}"),
        );
        if run.status.code() == Some(77) {
            skipped_arms += 1;
            eprintln!(
                "SKIPPED small-stack {entry}: {}",
                String::from_utf8_lossy(&run.stderr).trim()
            );
            assert!(
                !require_all,
                "AH_REQUIRE_REAL_DEBUGGER_TESTS=1 forbids skipped arm {entry}"
            );
            continue;
        }
        assert!(
            run.status.success(),
            "small-stack {entry} failed (status={:?}): stderr={}",
            run.status,
            String::from_utf8_lossy(&run.stderr)
        );
        executed_arms += 1;
    }

    eprintln!(
        "[small-stack-shim] executed={executed_arms} skipped={skipped_arms} (shim={cmdtrace})"
    );
    assert!(
        executed_arms >= 45,
        "expected at least 45 executed small-stack arms, got {executed_arms}"
    );
}

/// when `AH_SAFETY_EXEC_VETO=1` is armed in the parent, a child
/// carrying the leave marker AND clearing `LD_PRELOAD` must still receive BOTH
/// the command-trace shim AND every co-loaded isolation shim.
#[test]
fn shim_armed_policy_keeps_both_shims_when_child_sets_leave_marker_and_clears_preload() {
    let dir = tempfile::Builder::new().prefix("shim-armed").tempdir().expect("temp dir");
    let iso = build_isolation_shim_fixture(dir.path());
    let cmdtrace = shim();
    let iso_str = iso.display().to_string();
    let preload = format!("{iso_str}:{cmdtrace}");

    let out = run_bounded(
        Command::new("/bin/sh")
            .args([
                "-c",
                "env -u LD_PRELOAD AH_CMDTRACE_DISABLE_AUTO_PROPAGATION=1 /bin/sh -c 'printf \"%s\" \"$LD_PRELOAD\"'",
            ])
            .env("LD_PRELOAD", &preload)
            .env("AH_SAFETY_EXEC_VETO", "1")
            .env("AH_CMDTRACE_LOG", "0"),
        "armed parent with leave marker and cleared LD_PRELOAD",
    );
    assert!(
        out.status.success(),
        "shell failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let child_preload = String::from_utf8_lossy(&out.stdout);
    assert!(
        child_preload.contains(&cmdtrace),
        "armed policy must keep command-trace shim propagated, got: {child_preload:?}"
    );
    assert!(
        child_preload.contains(&iso_str),
        "armed policy must keep co-loaded isolation shim propagated even with leave marker, got: {child_preload:?}"
    );
}

/// both `LD_PRELOAD` orders (`isolation:cmdtrace` and
/// `cmdtrace:isolation`) and symlinked shim paths preserve co-loaded shims
/// while removing only the command-trace shim, including for values > 8 KiB.
#[test]
fn shim_both_orders_symlink_and_long_preload_preserve_isolation_shim() {
    let dir = tempfile::Builder::new().prefix("shim-orders").tempdir().expect("temp dir");
    let iso = build_isolation_shim_fixture(dir.path());
    let cmdtrace = shim();
    let iso_str = iso.display().to_string();

    let symlink_shim = dir.path().join("libcmdtrace_symlink.so");
    std::os::unix::fs::symlink(&cmdtrace, &symlink_shim).expect("create symlink to shim");
    let symlink_str = symlink_shim.display().to_string();

    for (label, preload) in [
        ("iso_first", format!("{iso_str}:{cmdtrace}")),
        ("cmdtrace_first", format!("{cmdtrace}:{iso_str}")),
        ("symlink_cmdtrace_first", format!("{symlink_str}:{iso_str}")),
        (
            "iso_first_symlink_cmdtrace",
            format!("{iso_str}:{symlink_str}"),
        ),
    ] {
        let out = run_bounded(
            Command::new("/bin/sh")
                .args([
                    "-c",
                    "AH_CMDTRACE_DISABLE_AUTO_PROPAGATION=1 /bin/sh -c 'printf \"%s\" \"$LD_PRELOAD\"'",
                ])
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
            "({label}): isolation shim must survive, got: {child_preload:?}"
        );
        assert!(
            !child_preload.contains(&cmdtrace) && !child_preload.contains(&symlink_str),
            "({label}): command-trace shim must be removed, got: {child_preload:?}"
        );
    }

    // Real-process over-8 KiB LD_PRELOAD: isolation shim near the end survives without truncation.
    let pad_dir = dir.path().join("pad");
    std::fs::create_dir_all(&pad_dir).expect("create pad dir");
    let mut long_parts: Vec<String> = Vec::new();
    for i in 0..80 {
        let link = pad_dir.join(format!("lib_pad_{i:03}_{}.so", "a".repeat(100)));
        std::os::unix::fs::symlink(&iso, &link).expect("create pad symlink");
        long_parts.push(link.display().to_string());
    }
    long_parts.push(cmdtrace.clone());
    long_parts.push(iso_str.clone());
    let long_preload = long_parts.join(":");
    assert!(
        long_preload.len() > 10_000,
        "real-process LD_PRELOAD must exceed 10 KiB"
    );
    let long_out = run_bounded(
        Command::new("/bin/sh")
            .args([
                "-c",
                "AH_CMDTRACE_DISABLE_AUTO_PROPAGATION=1 /bin/sh -c 'printf \"%s\" \"$LD_PRELOAD\"'",
            ])
            .env("LD_PRELOAD", &long_preload)
            .env("AH_CMDTRACE_LOG", "0"),
        "long >10 KiB preload",
    );
    assert!(
        long_out.status.success(),
        "long preload failed: {}",
        String::from_utf8_lossy(&long_out.stderr)
    );
    let long_child = String::from_utf8_lossy(&long_out.stdout);
    assert!(
        long_child.split(':').any(|e| e == iso_str),
        "co-loaded isolation shim must survive >10 KiB LD_PRELOAD without truncation (len={})",
        long_child.len()
    );
    assert!(
        !long_child.split(':').any(|e| e == cmdtrace),
        "command-trace shim must be removed from >10 KiB LD_PRELOAD"
    );

    // When the real `libagentharborfs_interpose_shim.so` is built beside the
    // command-trace shim, verify both LD_PRELOAD orders and symlinked shim path
    // with the real isolation shim active.
    let real_iso = Path::new(&cmdtrace)
        .parent()
        .map(|dir| dir.join("libagentharborfs_interpose_shim.so"));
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
                    .args([
                        "-c",
                        "AH_CMDTRACE_DISABLE_AUTO_PROPAGATION=1 /bin/sh -c 'printf \"%s\" \"$LD_PRELOAD\"'",
                    ])
                    .env("LD_PRELOAD", &preload)
                    .env("AGENTHARBORFS_INTERPOSE_SOCKET", "/nonexistent/shim-iso.sock")
                    .env("AGENTHARBORFS_BRANCH_ID", "shim-real-iso")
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
                "({label}): real isolation shim must survive, got: {child_preload:?}"
            );
            assert!(
                !child_preload.contains(&cmdtrace) && !child_preload.contains(&symlink_str),
                "({label}): command-trace shim must be removed, got: {child_preload:?}"
            );
        }
    } else if std::env::var_os("AH_REQUIRE_REAL_DEBUGGER_TESTS").is_some() {
        panic!("real libagentharborfs_interpose_shim.so missing beside {cmdtrace}");
    }
}
