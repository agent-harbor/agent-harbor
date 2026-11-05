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

#![cfg(all(target_os = "linux", target_env = "gnu"))]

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

#[test]
fn a_shell_runs_with_two_copies_of_the_shim_preloaded_in_either_order() {
    // A stackable-hooks library loaded into this test process (an agent
    // running the suite from its `ah` session) re-injects itself into the
    // children it spawns: run so, the children loaded that shim instead of
    // the preload set below, and the test passed whatever the shims under
    // test did. The registry symbol finds such a library even when it has
    // removed itself from `LD_PRELOAD`.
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
