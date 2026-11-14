// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The shim's exec hooks change the environment of a child forked by a
//! multithreaded program without the C library's environment setters.
//!
//! Spec: `specs/Command-Execution-Tracing.md`  "1. Self-Reporting Shim
//! Initialization" (the fork-to-exec rule). Issue:
//! `issues/2026-11-04-a-cargo-child-deadlocks-under-the-command-trace-shim-while-holding-the-target-cargo-lock.org`.
//!
//! The exec hooks consume the one-shot `AH_CMDTRACE_PASSTHROUGH` marker, and
//! clear a stale `AH_CMDTRACE_SKIP_REWRITE` guard in allowlist mode, before
//! the exec. glibc's `setenv`, `unsetenv`, `putenv` and `clearenv` all take
//! a private lock that `fork` does not reset in the child, and the shim's
//! exec hook on any other thread of the parent holds it while it consumes the
//! marker there. A child forked at that moment that removed the marker with
//! `unsetenv` waited on the lock for ever, before its exec, holding every
//! descriptor it inherited (the core of such a child: `__lll_lock_wait_private`
//! ← `unsetenv` ← `fork_window::remove_var` ← `PassthroughConfig::from_env` ←
//! the `execvp` hook ← `Command::spawn`).
//!
//! The cases run **this test binary** as the multithreaded program under the
//! shim (the helper is a constructor, as in `fork_exec_window.rs`), and start
//! its children with `Command` and a `pre_exec` closure, which makes the
//! standard library `fork` + `execvp` instead of `posix_spawn`, as the
//! `jobserver` crate makes cargo do for every rustc. Two kinds of evidence:
//!
//! * **Tripwire** (`spawn`): `tests/support/fork_env_setter_guard.c`,
//!   compiled by the test, is preloaded in front of the shim and ends the
//!   process with exit status 97 at the first call to one of the four setters
//!   between a multithreaded `fork` and `exec`. A race that happens not to hit
//!   proves nothing; this proves each path that removes a variable in the
//!   child never makes the call at all, and the image the child execs checks
//!   that the variable is gone all the same. Two sanity cases show the
//!   tripwire fires on a deliberate `unsetenv` in the window and stays quiet
//!   for the setters a multithreaded parent calls outside it.
//! * **Stress** (`hammer`): a second thread keeps the shim's exec hook busy
//!   consuming a marker it re-arms with `setenv` (in a large environment, so
//!   glibc holds its lock for a long time), while the main thread starts 60
//!   children with `fork` + `exec`. Before the fix a child blocked in
//!   `unsetenv` within the first few spawns in most runs. The helper runs in
//!   its own process group, which is killed at a deadline, so a hang fails
//!   the test instead of the run. A control runs the same program without the
//!   shim.
//!
//! Stand-ins, and why: the guard is a test-only interposer over four C
//! library functions, because the property is "the call is never made", which
//! no observation of a lucky run can show; it forwards every call it does not
//! trip on, so it changes nothing else. The recorder socket is a path nobody
//! listens on: the shim fails open there as it does for any traced program
//! whose recorder is gone, and these cases are about the environment, not the
//! report (the reporting of fork + exec children is covered with a live
//! recorder in `fork_exec_window.rs`). The shim, the C library, the processes
//! and the filesystem are real.

#![cfg(target_os = "linux")]

use ah_process_output::ReliableOutput;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Selects the helper: `spawn` (one guarded child, see [`Scenario`]),
/// `hammer` (the stress program) or `probe` (the image the children exec).
const HELPER_ENV: &str = "AH_TEST_FORK_ENV_HELPER";
/// The `spawn` helper's [`Scenario`].
const SCENARIO_ENV: &str = "AH_TEST_FORK_ENV_SCENARIO";
/// For the `probe`: a variable the exec'd image must not have.
const PROBE_ABSENT_ENV: &str = "AH_TEST_FORK_ENV_PROBE_ABSENT";
/// Arms the guard (read by `fork_env_setter_guard.c` at load).
const GUARD_ARM_ENV: &str = "AH_FORK_WINDOW_GUARD";

/// The shim's variables these cases drive (`src/passthrough.rs`).
const PASSTHROUGH_MARKER: &str = "AH_CMDTRACE_PASSTHROUGH";
const SKIP_REWRITE: &str = "AH_CMDTRACE_SKIP_REWRITE";
const ALLOWLIST_SOCKET: &str = "AH_CMDTRACE_ALLOWLIST_SOCKET";

/// The exit status the guard ends a process with, and the line it writes.
const GUARD_EXIT_STATUS: i32 = 97;
const GUARD_LINE: &str = "[fork-env-setter-guard]";

/// Exit codes the helpers report a failed precondition with.
const EXIT_SPAWN_FAILED: i32 = 91;
const EXIT_SETUP_FAILED: i32 = 92;
const EXIT_PROBE_SAW_VARIABLE: i32 = 96;
const EXIT_CHILD_SIGNALLED: i32 = 98;

/// Children the stress helper starts. Each is one fork + exec; with the
/// hammer thread running, the chance that none of them forks while glibc's
/// environment lock is held is small (see the module comment).
const SPAWNS: usize = 60;

/// Size of the environment glibc's setters scan under their lock in the
/// stress helper. These variables are never touched; they make each scan,
/// and so each hold of the lock, long.
const BALLAST_VARS: usize = 4000;

/// The bound on one stress run. A healthy run takes a few seconds (a debug
/// build of the shim and a busy second thread); the bound only exists so that
/// a deadlock fails the test instead of hanging it.
const HAMMER_LIMIT: Duration = Duration::from_secs(60);

/// The bound on one `spawn` helper run: one child, well under a second when
/// healthy.
const SPAWN_LIMIT: Duration = Duration::from_secs(30);

/// What the `spawn` helper's child does in the window, and what its exec'd
/// image must find.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scenario {
    /// The child is started with the passthrough marker and nothing else:
    /// the exec hook consumes the marker (`PassthroughConfig::from_env`).
    Passthrough,
    /// Allowlist mode with a stale skip guard: the exec hook clears
    /// `AH_CMDTRACE_SKIP_REWRITE` and keeps the marker.
    StaleSkipGuard,
    /// The guard's sanity case: the `pre_exec` closure calls `unsetenv`.
    DeliberateUnsetenv,
    /// The guard's other sanity case: the multithreaded parent calls
    /// `setenv`, `unsetenv` and `putenv` itself; the child does nothing.
    SettersOutsideTheWindow,
}

impl Scenario {
    const ALL: [Self; 4] = [
        Self::Passthrough,
        Self::StaleSkipGuard,
        Self::DeliberateUnsetenv,
        Self::SettersOutsideTheWindow,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Passthrough => "passthrough",
            Self::StaleSkipGuard => "stale-skip-guard",
            Self::DeliberateUnsetenv => "deliberate-unsetenv",
            Self::SettersOutsideTheWindow => "setters-outside-the-window",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|scenario| scenario.name() == name)
    }
}

#[ctor::ctor]
fn fork_env_helper() {
    let Some(mode) = std::env::var_os(HELPER_ENV) else {
        return;
    };
    let code = match mode.to_str() {
        Some("spawn") => helper::spawn(),
        Some("hammer") => helper::hammer(),
        Some("probe") => helper::probe(),
        _ => EXIT_SETUP_FAILED,
    };
    // SAFETY: ends the helper through the hooked libc `exit`, as a program's
    // `main` returning would.
    unsafe { libc::exit(code) };
}

mod helper {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// The image every child execs: it checks the environment it was given.
    pub(super) fn probe() -> i32 {
        match std::env::var_os(PROBE_ABSENT_ENV) {
            Some(name) if std::env::var_os(&name).is_some() => EXIT_PROBE_SAW_VARIABLE,
            _ => 0,
        }
    }

    /// A child of `exe` started the way cargo starts rustc: `fork` + `execvp`
    /// (forced by the `pre_exec` closure), standard streams redirected with
    /// `dup2` in the child. The closure runs `in_window` in the child.
    fn fork_exec_command(exe: &Path, in_window: fn() -> std::io::Result<()>) -> Command {
        let mut command = Command::new(exe);
        command
            .env(HELPER_ENV, "probe")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        // SAFETY: the closures passed here make only the calls under test.
        unsafe { command.pre_exec(in_window) };
        command
    }

    /// The child's exit code, or [`EXIT_CHILD_SIGNALLED`].
    fn exit_code(command: &mut Command) -> i32 {
        match command.status() {
            Ok(status) => status.code().unwrap_or(EXIT_CHILD_SIGNALLED),
            Err(_) => EXIT_SPAWN_FAILED,
        }
    }

    /// One child per [`Scenario`], started while a second thread exists; the
    /// helper exits with the child's exit code.
    pub(super) fn spawn() -> i32 {
        let Some(scenario) =
            std::env::var(SCENARIO_ENV).ok().as_deref().and_then(Scenario::from_name)
        else {
            return EXIT_SETUP_FAILED;
        };
        let Ok(exe) = std::env::current_exe() else {
            return EXIT_SETUP_FAILED;
        };

        // The second thread only has to exist while the main thread forks:
        // what is checked is which calls the child makes, not a race.
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let second = std::thread::spawn(move || {
            let _ = release_rx.recv();
        });

        let code = match scenario {
            Scenario::Passthrough => exit_code(
                fork_exec_command(&exe, || Ok(()))
                    .env(PASSTHROUGH_MARKER, "1")
                    .env(PROBE_ABSENT_ENV, PASSTHROUGH_MARKER),
            ),
            Scenario::StaleSkipGuard => exit_code(
                fork_exec_command(&exe, || Ok(()))
                    .env(PASSTHROUGH_MARKER, "1")
                    .env(SKIP_REWRITE, "1")
                    // Only its presence selects allowlist mode here: no
                    // passthrough configuration is built without a session
                    // socket, so nothing connects to it.
                    .env(ALLOWLIST_SOCKET, "/nonexistent/ah-test-allowlist.sock")
                    .env(PROBE_ABSENT_ENV, SKIP_REWRITE),
            ),
            Scenario::DeliberateUnsetenv => exit_code(&mut fork_exec_command(&exe, || {
                // SAFETY: a NUL-terminated name. This is the call the guard
                // forbids; making it here is the point of the case.
                unsafe { libc::unsetenv(c"AH_TEST_FORK_ENV_DELIBERATE".as_ptr()) };
                Ok(())
            })),
            Scenario::SettersOutsideTheWindow => {
                // SAFETY: NUL-terminated strings; `putenv` keeps a pointer to
                // a string with static lifetime. No other thread of this
                // process reads or changes the environment while they run.
                unsafe {
                    libc::setenv(c"AH_TEST_FORK_ENV_OUTSIDE".as_ptr(), c"1".as_ptr(), 1);
                    libc::unsetenv(c"AH_TEST_FORK_ENV_OUTSIDE".as_ptr());
                    libc::putenv(c"AH_TEST_FORK_ENV_PUT=1".as_ptr().cast_mut());
                }
                exit_code(&mut fork_exec_command(&exe, || Ok(())))
            }
        };
        let _ = release_tx.send(());
        let _ = second.join();
        code
    }

    /// The stress program: see the module comment.
    pub(super) fn hammer() -> i32 {
        let Ok(exe) = std::env::current_exe() else {
            return EXIT_SETUP_FAILED;
        };
        for n in 0..BALLAST_VARS {
            // SAFETY: still single-threaded here (no other thread exists yet).
            #[allow(unused_unsafe)]
            unsafe {
                std::env::set_var(format!("AH_TEST_BALLAST_{n}"), "x");
            }
        }

        // The other thread keeps the shim busy inside its exec hook. Each
        // iteration re-arms the one-shot passthrough marker with the C
        // library's `setenv` and calls `execve` on a path that does not
        // exist, which fails with `ENOENT` after the hook ran; the hook
        // consumes the marker (with `unsetenv`, in this process). So glibc's
        // environment lock is held for a large share of the time, and a child
        // forked by the main thread often starts with the marker set.
        let stop = Arc::new(AtomicBool::new(false));
        let hammer = {
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                let argv: [*const libc::c_char; 2] =
                    [c"ah-test-missing".as_ptr(), std::ptr::null()];
                let envp: [*const libc::c_char; 1] = [std::ptr::null()];
                while !stop.load(Ordering::Relaxed) {
                    // SAFETY: NUL-terminated strings and NULL-terminated
                    // arrays; `execve` of a missing path only returns -1.
                    // This is the only thread that changes the environment.
                    unsafe {
                        libc::setenv(c"AH_CMDTRACE_PASSTHROUGH".as_ptr(), c"1".as_ptr(), 1);
                        libc::execve(
                            c"/nonexistent/ah-test-missing".as_ptr(),
                            argv.as_ptr(),
                            envp.as_ptr(),
                        );
                    }
                }
            })
        };

        let mut code = 0;
        for _ in 0..SPAWNS {
            let child = exit_code(&mut fork_exec_command(&exe, || Ok(())));
            if child != 0 {
                code = child;
                break;
            }
        }
        stop.store(true, Ordering::Relaxed);
        let _ = hammer.join();
        code
    }
}

/// How one helper run ended.
struct Outcome {
    /// `None`: it hit the deadline and its process group was killed.
    exit_code: Option<i32>,
    elapsed: Duration,
    /// The helper's (and its children's) standard error.
    stderr_log: PathBuf,
}

impl Outcome {
    fn stderr(&self) -> String {
        std::fs::read_to_string(&self.stderr_log).unwrap_or_default()
    }

    /// Where the log is, and how large, for a failure message.
    fn log_note(&self) -> String {
        let size = std::fs::metadata(&self.stderr_log).map(|m| m.len()).unwrap_or(0);
        format!("log: {} ({size} bytes)", self.stderr_log.display())
    }
}

/// Run the helper `mode` with `preload` and `env`, in its own process group,
/// killing the whole group at `limit`: a deadlocked grandchild would
/// otherwise outlive the test. Standard error goes to a log in `dir`.
fn run_helper(
    dir: &Path,
    mode: &str,
    preload: &[PathBuf],
    env: &[(&str, &str)],
    limit: Duration,
) -> Outcome {
    let stderr_log = dir.join(format!("{mode}-{}.stderr", env_tag(env)));
    let mut command = Command::new(std::env::current_exe().expect("this test binary"));
    command
        .env_clear()
        .env(HELPER_ENV, mode)
        // A recorder nobody listens on: see the module comment.
        .env("AH_CMDTRACE_SOCKET", dir.join("nobody-listens.sock"))
        .env("AH_CMDTRACE_LOG", "0")
        .env("HOME", dir)
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&stderr_log).expect("stderr log"))
        .process_group(0);
    if !preload.is_empty() {
        let joined: Vec<String> =
            preload.iter().map(|path| path.to_string_lossy().into_owned()).collect();
        command.env("LD_PRELOAD", joined.join(":"));
    }
    for (key, value) in env {
        command.env(key, value);
    }
    let started = Instant::now();
    let mut child = command.spawn().expect("spawn the helper");
    let pgid = child.id() as libc::pid_t;
    let exit_code = loop {
        if let Some(status) = child.try_wait().expect("wait") {
            break Some(status.code().unwrap_or(EXIT_CHILD_SIGNALLED));
        }
        if started.elapsed() >= limit {
            // Record where the group is stuck before killing it.
            let mut log =
                std::fs::OpenOptions::new().append(true).open(&stderr_log).expect("stderr log");
            let _ = std::io::Write::write_all(&mut log, process_group_snapshot(pgid).as_bytes());
            // SAFETY: signals the helper's own process group.
            unsafe { libc::kill(-pgid, libc::SIGKILL) };
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    // Reap anything the helper's group left behind on the success path too.
    // SAFETY: as above.
    unsafe { libc::kill(-pgid, libc::SIGKILL) };
    Outcome {
        exit_code,
        elapsed: started.elapsed(),
        stderr_log,
    }
}

/// One line per live process of process group `pgid`: its state, the
/// kernel function it waits in and the system call it is blocked in (the
/// first number of `/proc/<pid>/syscall`; 202 is `futex` on x86-64), so a
/// hang's log shows which processes were stuck and how.
fn process_group_snapshot(pgid: libc::pid_t) -> String {
    let mut snapshot = format!("[test] deadline reached; process group {pgid}:\n");
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return snapshot;
    };
    let read = |pid: i32, name: &str| {
        std::fs::read_to_string(format!("/proc/{pid}/{name}"))
            .unwrap_or_default()
            .trim()
            .to_owned()
    };
    for pid in entries.flatten().filter_map(|e| e.file_name().to_str()?.parse::<i32>().ok()) {
        let stat = read(pid, "stat");
        // Fields after the parenthesised command: state, ppid, pgrp, ...
        let Some(fields) = stat.rsplit_once(')').map(|(_, rest)| rest.split_whitespace()) else {
            continue;
        };
        let fields: Vec<&str> = fields.collect();
        if fields.get(2).and_then(|f| f.parse::<i32>().ok()) != Some(pgid) {
            continue;
        }
        snapshot.push_str(&format!(
            "  pid {pid} ppid {} state {} wchan {} syscall [{}]\n",
            fields.get(1).unwrap_or(&"?"),
            fields.first().unwrap_or(&"?"),
            read(pid, "wchan"),
            read(pid, "syscall"),
        ));
    }
    snapshot
}

/// A file-name-safe tag for a helper run's log.
fn env_tag(env: &[(&str, &str)]) -> String {
    env.iter()
        .find(|(key, _)| *key == SCENARIO_ENV)
        .map_or_else(|| "run".to_owned(), |(_, value)| (*value).to_owned())
}

/// Compile the guard into `dir` with the C compiler of the development
/// environment (`$CC`, else `cc`), and return the library.
fn build_guard(dir: &Path) -> PathBuf {
    let source =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/fork_env_setter_guard.c");
    let library = dir.join("libfork_env_setter_guard.so");
    let compiler = std::env::var_os("CC").unwrap_or_else(|| "cc".into());
    let output = Command::new(&compiler)
        .args(["-shared", "-fPIC", "-O1", "-Wall", "-Werror", "-o"])
        .arg(&library)
        .arg(&source)
        .arg("-ldl")
        .reliable_output()
        .unwrap_or_else(|e| {
            panic!(
                "the guard needs a C compiler ({}): {e}",
                Path::new(&compiler).display()
            )
        });
    assert!(
        output.status.success(),
        "compiling {} failed:\n{}",
        source.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    library
}

/// A short-named temporary directory (the recorder socket path lives in it
/// and `sun_path` holds 108 bytes), kept when the test fails so its logs can
/// be read.
fn temp_dir() -> tempfile::TempDir {
    tempfile::Builder::new().prefix("forkenv").tempdir().expect("temp dir")
}

/// Run `scenario` with the guard in front of the shim.
fn run_guarded(scenario: Scenario) -> (Outcome, tempfile::TempDir) {
    let dir = temp_dir();
    let shim = ah_safety_harness::locate_command_trace_shim().expect("the built shim");
    let guard = build_guard(dir.path());
    let outcome = run_helper(
        dir.path(),
        "spawn",
        &[guard, shim],
        &[(SCENARIO_ENV, scenario.name()), (GUARD_ARM_ENV, "1")],
        SPAWN_LIMIT,
    );
    (outcome, dir)
}

/// Assert that a guarded run's child neither tripped the guard nor failed.
fn assert_window_clean(scenario: Scenario) {
    let (outcome, dir) = run_guarded(scenario);
    let stderr = outcome.stderr();
    if outcome.exit_code == Some(0) && !stderr.contains(GUARD_LINE) {
        return;
    }
    let note = outcome.log_note();
    let _ = dir.keep();
    panic!(
        "{scenario:?}: the child of a multithreaded fork did not exec cleanly: exit {:?} \
         ({GUARD_EXIT_STATUS} = it called an environment setter before exec, \
         {EXIT_PROBE_SAW_VARIABLE} = the exec'd image still had the variable, None = it hung \
         and was killed after {:?}); {note}\n{}",
        outcome.exit_code,
        outcome.elapsed,
        stderr.trim()
    );
}

// ── Tripwire cases ──────────────────────────────────────────────────────────

/// The guard ends a child that calls `unsetenv` between a multithreaded
/// `fork` and its `exec`: the cases below would detect the defect.
#[test]
fn the_guard_ends_a_child_that_calls_unsetenv_in_the_fork_window() {
    let (outcome, dir) = run_guarded(Scenario::DeliberateUnsetenv);
    let stderr = outcome.stderr();
    if outcome.exit_code == Some(GUARD_EXIT_STATUS)
        && stderr.contains(&format!("{GUARD_LINE} unsetenv called"))
    {
        return;
    }
    let note = outcome.log_note();
    let _ = dir.keep();
    panic!(
        "the guard did not end the child that called unsetenv in the window: exit {:?}; \
         {note}\n{}",
        outcome.exit_code,
        stderr.trim()
    );
}

/// The guard leaves alone the setters a multithreaded parent calls outside
/// any fork window, so its silence in the cases below means something.
#[test]
fn the_guard_ignores_setters_called_outside_the_fork_window() {
    assert_window_clean(Scenario::SettersOutsideTheWindow);
}

/// A child forked by a multithreaded program with the passthrough marker
/// set has the marker consumed by the exec hook without a C library
/// environment setter, and the image it execs no longer has it.
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn the_passthrough_marker_is_consumed_in_a_forked_child_without_unsetenv() {
    assert_window_clean(Scenario::Passthrough);
}

/// In allowlist mode the exec hook of such a child clears a stale skip guard
/// the same way.
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn a_stale_skip_guard_is_cleared_in_a_forked_child_without_unsetenv() {
    assert_window_clean(Scenario::StaleSkipGuard);
}

// ── Stress cases ────────────────────────────────────────────────────────────

/// Run the stress program under `preload` and fail the test unless it
/// finished every spawn.
fn assert_hammer_finishes(preload: &[PathBuf], what: &str) {
    let dir = temp_dir();
    let outcome = run_helper(dir.path(), "hammer", preload, &[], HAMMER_LIMIT);
    if outcome.exit_code == Some(0) {
        return;
    }
    let note = outcome.log_note();
    let stderr = outcome.stderr();
    let _ = dir.keep();
    panic!(
        "{what}: the multithreaded program did not finish its {SPAWNS} fork + exec spawns: exit \
         {:?} after {:?} (None = a forked child deadlocked before exec and the process group was \
         killed at {HAMMER_LIMIT:?}; {EXIT_SPAWN_FAILED} = a spawn failed); {note}\n{}",
        outcome.exit_code,
        outcome.elapsed,
        stderr.trim()
    );
}

/// Sanity check of the harness: the same program without the shim finishes,
/// so a failure of the case below is the shim's, not the helper's.
#[test]
fn the_environment_hammer_finishes_without_the_shim() {
    assert_hammer_finishes(&[], "without the shim");
}

/// A multithreaded program starting fork + exec children finishes under the
/// shim although another thread holds glibc's environment lock most of the
/// time, inside the shim's own exec hook among other places.
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn fork_exec_children_do_not_wait_on_the_environment_lock_under_the_shim() {
    let shim = ah_safety_harness::locate_command_trace_shim().expect("the built shim");
    assert_hammer_finishes(&[shim], "under the shim");
}
