// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Two copies of the command-trace shim preloaded into one process.
//!
//! An agent that `ah` launches from inside an `ah` session gets a second copy
//! of the shim on top of the session's (the MITM launcher's
//! `Redirector::Native`, a nested `ah` launch). Every copy exports the same
//! hooked symbols and stackable-hooks' dispatchers, and each must still reach
//! the real libc function exactly once (issue 2026-11-02, a second
//! command-trace shim preloaded under an Agent Harbor session overflows the
//! stack). The shell also runs an external program, because a shim's
//! `execve` hook walks the shared propagation registry: two copies once
//! linked it into a cycle, and the walk then grew the process without bound.
//!
//! `a_shell_runs_with_an_older_copy_of_stackable_hooks_preloaded_first`
//! loads a stand-in for an older, installed shim ahead of the current one
//! (a test-built shim under an `ah` session that preloads an older release).
//! The stand-in is a small C library compiled by the test. It is a fake by
//! necessity: an older shim cannot be built from this tree, and a binary of
//! one is not available to the test. It exports exactly the symbols through
//! which copies of stackable-hooks find and call each other, for `getpid`
//! only, with the behaviour they had before the current resolver: its real
//! function is `dlsym(RTLD_NEXT)`, which finds the current shim's hook. It
//! has no `execve` hook and does not export the propagation node that copies
//! older than 0d108c7e86 exported, so it does not cover how older copies
//! propagate across `execve`; a second, unrelated `getpid` interposer is
//! loaded ahead of it in one case.

#![cfg(all(target_os = "linux", target_env = "gnu"))]

use ah_process_output::ReliableOutput;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use ah_command_trace_e2e_tests::find_shim_path;

/// The address space each shell (and each process it starts) may use: far
/// more than a shell with two shims needs, and little enough that a runaway
/// costs the host nothing it cannot spare.
const SHELL_ADDRESS_SPACE: libc::rlim_t = 1 << 30;

/// How long a shell may take before it counts as hung.
const SHELL_LIMIT: Duration = Duration::from_secs(20);

/// What a shell did: its status (`None`: killed after [`SHELL_LIMIT`]),
/// stdout and stderr.
struct ShellRun {
    status: Option<std::process::ExitStatus>,
    stdout: String,
    stderr: String,
}

/// Run `/bin/sh` with `preload` as `LD_PRELOAD` and no command-trace server,
/// so the shims stay passive and only their dispatch is exercised. The
/// shell runs `/bin/sh` again (an `execve` through both shims) and is held
/// to [`SHELL_ADDRESS_SPACE`] and [`SHELL_LIMIT`].
fn run_shell(preload: &[&Path]) -> ShellRun {
    let preload = preload
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(":");
    let dir = tempfile::tempdir().expect("output directory");
    let stdout_path = dir.path().join("stdout");
    let stderr_path = dir.path().join("stderr");
    let mut command = Command::new("/bin/sh");
    command
        .args(["-c", "echo pid=$$; /bin/sh -c 'echo child=$$'"])
        .env("LD_PRELOAD", preload)
        .env_remove("AH_CMDTRACE_SOCKET")
        .env_remove("AH_CMDTRACE_LOG")
        .stdout(std::fs::File::create(&stdout_path).expect("stdout file"))
        .stderr(std::fs::File::create(&stderr_path).expect("stderr file"))
        // Its own process group, so a hung shell's children are killed too.
        .process_group(0);
    // SAFETY: `setrlimit` is async-signal-safe and touches only the child.
    unsafe {
        command.pre_exec(|| {
            let limit = libc::rlimit {
                rlim_cur: SHELL_ADDRESS_SPACE,
                rlim_max: SHELL_ADDRESS_SPACE,
            };
            if libc::setrlimit(libc::RLIMIT_AS, &limit) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn().expect("spawn /bin/sh");
    let deadline = Instant::now() + SHELL_LIMIT;
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait for /bin/sh") {
            break Some(status);
        }
        if Instant::now() > deadline {
            // SAFETY: the group is the child's own (`process_group(0)`).
            unsafe {
                libc::killpg(child.id() as libc::pid_t, libc::SIGKILL);
            }
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    ShellRun {
        status,
        stdout: std::fs::read_to_string(&stdout_path).unwrap_or_default(),
        stderr: std::fs::read_to_string(&stderr_path).unwrap_or_default(),
    }
}

/// Fail unless this test process is free of stackable-hooks libraries.
///
/// A stackable-hooks library loaded into this test process (an agent running
/// the suite from its `ah` session) re-injects itself into the children it
/// spawns: run so, the children loaded that shim instead of the preload set
/// the test gives them, and the test passed whatever the shims under test
/// did. The registry symbol finds such a library even when it has removed
/// itself from `LD_PRELOAD`.
fn assert_no_stackable_library_loaded() {
    let loaded = unsafe {
        !libc::dlsym(
            libc::RTLD_DEFAULT,
            c"__STACKABLE_PROPAGATION_REGISTRY".as_ptr(),
        )
        .is_null()
    };
    assert!(
        !loaded,
        "a stackable-hooks library (a command-trace shim) is loaded into this test process \
         (LD_PRELOAD={:?}); it rewrites the LD_PRELOAD this test gives its children. Run the \
         test outside an `ah` session, or with `env -u LD_PRELOAD -u AH_CMDTRACE_SOCKET just \
         test-rust-package-focused ah-command-trace-e2e-tests --test stacked_shims`",
        std::env::var("LD_PRELOAD").unwrap_or_default()
    );
}

#[test]
fn a_shell_runs_with_two_copies_of_the_shim_preloaded_in_either_order() {
    assert_no_stackable_library_loaded();
    let shim = find_shim_path();
    // A second file is a second object to the dynamic loader, as a second
    // install of the shim is.
    let dir = tempfile::tempdir().expect("temporary directory");
    let copy = dir.path().join("libah_command_trace_shim_copy.so");
    std::fs::copy(&shim, &copy).expect("copy the shim");

    let single = run_shell(&[&shim]);
    assert!(
        single.status.is_some_and(|status| status.success()),
        "one copy of the shim must run the shell: {:?}, stderr: {}",
        single.status,
        single.stderr
    );

    for order in [
        [shim.as_path(), copy.as_path()],
        [copy.as_path(), shim.as_path()],
    ] {
        let run = run_shell(&order);
        assert!(
            run.status.is_some_and(|status| status.success()),
            "the shell must run with LD_PRELOAD={} {} (None: killed after {SHELL_LIMIT:?}): {:?}, \
             stdout: {}, stderr: {}",
            order[0].display(),
            order[1].display(),
            run.status,
            run.stdout,
            run.stderr
        );
        assert!(
            run.stdout.starts_with("pid=") && run.stdout.contains("child="),
            "the shell and the program it runs must both print, stdout: {}",
            run.stdout
        );
    }
}

/// The exports of a stackable-hooks library older than the current resolver
/// (DESIGN.md, Linux), for `getpid` only: the shared registry and the
/// propagation registry with the layouts of `__StackableShared_getpid` and
/// `PropagationRegistry`, the dispatcher, `call_next`, and `call_real`
/// resolving the real function with `dlsym(RTLD_NEXT)` alone. Its dispatcher
/// says once on stderr that it ran, so the test can tell that this copy was
/// the one the shell's `getpid` reached.
const OLDER_COPY_SOURCE: &str = r#"
#define _GNU_SOURCE
#include <dlfcn.h>
#include <pthread.h>
#include <sys/types.h>
#include <unistd.h>

struct node { struct node *next; pid_t (*hook)(struct node *); int priority; };
struct shared { pthread_mutex_t lock; struct node *head; void *real; };
struct registry { pthread_mutex_t lock; void *head; };

struct shared __STACKABLE_SHARED_getpid = { PTHREAD_MUTEX_INITIALIZER, 0, 0 };
struct registry __STACKABLE_PROPAGATION_REGISTRY = { PTHREAD_MUTEX_INITIALIZER, 0 };

struct shared *__stackable_get_shared_getpid(void) { return &__STACKABLE_SHARED_getpid; }

pid_t __stackable_call_real_getpid(struct shared *shared) {
    if (!shared->real) shared->real = dlsym(RTLD_NEXT, "getpid");
    return ((pid_t (*)(void))shared->real)();
}

pid_t __stackable_call_next_getpid(struct node *node) {
    struct shared *shared = __stackable_get_shared_getpid();
    struct node *next = node ? node->next : shared->head;
    return next ? next->hook(next) : __stackable_call_real_getpid(shared);
}

static int announced;

pid_t __stackable_dispatch_getpid(void) {
    if (!announced) {
        static const char line[] = "older-copy-dispatched-getpid\n";
        announced = 1;
        write(2, line, sizeof line - 1);
    }
    struct shared *shared = __stackable_get_shared_getpid();
    return shared->head ? shared->head->hook(shared->head)
                        : __stackable_call_real_getpid(shared);
}

pid_t getpid(void) { return __stackable_dispatch_getpid(); }
"#;

/// A library that interposes `getpid` without being a stackable-hooks copy:
/// its hook only forwards with `dlsym(RTLD_NEXT)`, as an unrelated preload
/// (a profiler, `libfaketime`) does.
const INTERPOSER_SOURCE: &str = r#"
#define _GNU_SOURCE
#include <dlfcn.h>
#include <sys/types.h>

pid_t getpid(void) {
    static pid_t (*next)(void);
    if (!next) next = (pid_t (*)(void))dlsym(RTLD_NEXT, "getpid");
    return next();
}
"#;

/// Compile `source` as the shared library `name` in `dir` and return its path.
fn build_library(dir: &Path, name: &str, source: &str) -> std::path::PathBuf {
    let source_path = dir.join(format!("{name}.c"));
    let library = dir.join(format!("lib{name}.so"));
    std::fs::write(&source_path, source).expect("write the library's source");
    let compile = Command::new("cc")
        .args(["-shared", "-fPIC", "-O1", "-o"])
        .arg(&library)
        .arg(&source_path)
        .args(["-ldl", "-lpthread"])
        .reliable_output()
        .expect("run cc");
    assert!(
        compile.status.success(),
        "cc failed to build {name} ({}): {}",
        compile.status,
        String::from_utf8_lossy(&compile.stderr)
    );
    library
}

/// Assert that `run` reached the older copy's dispatcher and completed.
fn assert_ran_through_the_older_copy(run: &ShellRun, preload: &str) {
    assert!(
        run.stderr.contains("older-copy-dispatched-getpid"),
        "with LD_PRELOAD={preload} the shell's getpid must reach the older copy's dispatcher, \
         or this test proves nothing: stderr: {}",
        run.stderr
    );
    assert!(
        run.status.is_some_and(|status| status.success()),
        "the shell must run with LD_PRELOAD={preload} (None: killed after {SHELL_LIMIT:?}; a \
         recursion between the copies ends in SIGSEGV): {:?}, stdout: {}, stderr: {}",
        run.status,
        run.stdout,
        run.stderr
    );
    assert!(
        run.stdout.starts_with("pid=") && run.stdout.contains("child="),
        "the shell and the program it runs must both print, stdout: {}",
        run.stdout
    );
}

#[test]
fn a_shell_runs_with_an_older_copy_of_stackable_hooks_preloaded_first() {
    assert_no_stackable_library_loaded();
    let dir = tempfile::tempdir().expect("temporary directory");
    let older = build_library(dir.path(), "older_stackable_copy", OLDER_COPY_SOURCE);
    let interposer = build_library(dir.path(), "getpid_interposer", INTERPOSER_SOURCE);
    let shim = find_shim_path();

    // The older copy alone runs the shell: the stand-in itself is sound.
    let alone = run_shell(&[&older]);
    assert!(
        alone.status.is_some_and(|status| status.success()),
        "the older copy alone must run the shell: {:?}, stderr: {}",
        alone.status,
        alone.stderr
    );

    // Older copy first, as an installed shim under a test-built one: the
    // older dispatcher's real function is the current shim's `getpid` hook.
    // Then the same behind an unrelated interposer, which wins the
    // process-wide lookup of `getpid` while the older copy's resolver still
    // lands on the current shim.
    for order in [
        vec![older.as_path(), shim.as_path()],
        vec![interposer.as_path(), older.as_path(), shim.as_path()],
    ] {
        let preload = order
            .iter()
            .map(|path| path.file_name().unwrap_or_default().to_string_lossy())
            .collect::<Vec<_>>()
            .join(":");
        assert_ran_through_the_older_copy(&run_shell(&order), &preload);
    }
}
