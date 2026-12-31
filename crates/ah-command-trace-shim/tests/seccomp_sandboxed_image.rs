// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The shim makes no syscall of its own in a process under a seccomp filter.
//!
//! Spec: `specs/Command-Execution-Tracing.md` § "10. Images that run under a
//! seccomp filter (Linux)".
//!
//! A sandboxed program (OpenSSH's `sshd-auth`, `pasta`) installs a filter that
//! kills the process on any syscall it did not list. The shim, preloaded into
//! it, used to report the program's own `exit` to the recorder: `getpid`, then
//! `getppid`, `socket` and `connect`. The kernel delivered SIGSYS.
//!
//! Each case runs **this test binary**, copied to a file of another name,
//! under the shim with a recorder listening. As a constructor (before
//! libtest's `main`, after the shim's own) the copy installs a filter that
//! kills on the shim's syscalls, performs one action a sandboxed program may
//! perform, and exits. Where the filter goes through the C library's `prctl`,
//! the shim sees it installed; where it goes through a raw syscall, only the
//! image's name tells the shim, and an unlisted name is killed. That control
//! proves the filter is not vacuous.
//!
//! The last cases arm the exec veto: silence covers the recording only, so a
//! destructive exec is still refused. They run inside the safety harness, as
//! `exec_check.rs` does: the only `rm` in reach is a stub that logs its argv.
//!
//! No mock: real shim, real recorder, real policy server, real kernel seccomp.

#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use ah_command_trace_proto::exec_veto::{EXEC_VETO_ENV, REFUSAL_PREFIX};
use ah_command_trace_proto::{REPORTS_END_SECCOMP_FILTER, ReportsEnd, Request};
use ah_command_trace_server::exec_policy::RemovalPolicy;
use ah_command_trace_server::test_utils::{ExecCheckServer, TestServer};
use ah_safety_harness::{
    EstablishedSafetyHarness, SafetyHarness, SafetyHarnessConfig, locate_command_trace_shim,
    veto_env,
};

/// `<how the filter is installed>:<what the program does next>`.
const HELPER_ENV: &str = "AH_TEST_SECCOMP_IMAGE_HELPER";
/// What the exec cases remove.
const TARGET_ENV: &str = "AH_TEST_SECCOMP_IMAGE_TARGET";
/// The recording `rm` stub they run. Not `/bin/rm`: where the host has none
/// (NixOS), the harness has nothing to bind its stub over.
const REMOVER_ENV: &str = "AH_TEST_SECCOMP_IMAGE_REMOVER";
const EXIT_SETUP_FAILED: i32 = 93;
const EXIT_ACTION_FAILED: i32 = 94;
const EXIT_UNKNOWN_CASE: i32 = 95;
/// The forked child of a case was killed by its filter.
const EXIT_CHILD_KILLED: i32 = 96;
const CASE_LIMIT: Duration = Duration::from_secs(30);
const RECORDER_LIMIT: Duration = Duration::from_secs(10);

/// What the shim calls to describe the process and to reach the recorder.
const REPORTING: &[i64] = &[
    libc::SYS_getpid,
    libc::SYS_getppid,
    libc::SYS_socket,
    libc::SYS_connect,
];
/// The same, and what dropping an open recorder connection calls.
const REPORTING_AND_CLOSING: &[i64] = &[
    libc::SYS_getpid,
    libc::SYS_getppid,
    libc::SYS_socket,
    libc::SYS_connect,
    libc::SYS_fstat,
    libc::SYS_newfstatat,
    libc::SYS_close,
];

/// What a hook calls while it waits for another thread to release a lock.
const WAITING: &[i64] = &[
    libc::SYS_getpid,
    libc::SYS_nanosleep,
    libc::SYS_clock_nanosleep,
];

/// What a new connection to the recorder takes.
const CONNECTING: &[i64] = &[libc::SYS_socket, libc::SYS_connect];

/// What copying a large write takes: more memory from the kernel.
const ALLOCATING: &[i64] = &[libc::SYS_getpid, libc::SYS_mmap, libc::SYS_brk];
/// Over glibc's 128 KiB `mmap` threshold, under a socket's default buffer.
static LARGE: [u8; 150_000] = [0; 150_000];

/// SECCOMP_RET_KILL_PROCESS (SIGSYS).
const KILL: u32 = 0x8000_0000;
/// SECCOMP_RET_ERRNO: the call fails with `EACCES`, the process goes on.
const FAIL: u32 = 0x0005_0000 | libc::EACCES as u32;

/// Install a filter that kills the process on `kill` and allows the rest.
unsafe fn install_filter(kill: &[i64], raw_syscall: bool) {
    unsafe { install_filter_answering(KILL, kill, raw_syscall) }
}

/// Install a filter that answers `listed` with `answer` and allows the rest.
unsafe fn install_filter_answering(answer: u32, listed: &[i64], raw_syscall: bool) {
    let statement = |code: u16, k: u32| libc::sock_filter {
        code,
        jt: 0,
        jf: 0,
        k,
    };
    // BPF_LD|BPF_W|BPF_ABS: A = seccomp_data.nr
    let mut program = vec![statement(0x20, 0)];
    for number in listed {
        // BPF_JMP|BPF_JEQ|BPF_K: the next instruction only for this number.
        program.push(libc::sock_filter {
            code: 0x15,
            jt: 0,
            jf: 1,
            k: *number as u32,
        });
        // BPF_RET|BPF_K
        program.push(statement(0x06, answer));
    }
    // SECCOMP_RET_ALLOW
    program.push(statement(0x06, 0x7fff_0000));
    let filter = libc::sock_fprog {
        len: program.len() as u16,
        filter: program.as_mut_ptr(),
    };
    // SAFETY: plain syscalls with valid arguments; the kernel copies the
    // filter during the call.
    let installed = unsafe {
        libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0
            && if raw_syscall {
                libc::syscall(
                    libc::SYS_prctl,
                    libc::PR_SET_SECCOMP,
                    2, // SECCOMP_MODE_FILTER
                    &raw const filter,
                    0,
                    0,
                ) == 0
            } else {
                libc::prctl(libc::PR_SET_SECCOMP, 2, &raw const filter) == 0
            }
    };
    if !installed {
        unsafe { libc::_exit(EXIT_SETUP_FAILED) };
    }
}

unsafe fn check(ok: bool) {
    if !ok {
        unsafe { libc::_exit(EXIT_ACTION_FAILED) };
    }
}

/// Fork and go on in the child. The parent checks how the child ended and ends
/// itself.
unsafe fn continue_in_child() {
    unsafe {
        let child = libc::fork();
        if child == 0 {
            return;
        }
        let mut status = 0;
        check(libc::waitpid(child, &raw mut status, 0) == child);
        if libc::WIFSIGNALED(status) && libc::WTERMSIG(status) == libc::SIGSYS {
            libc::_exit(EXIT_CHILD_KILLED);
        }
        check(status == 0);
        libc::exit(0);
    }
}

/// An exec that returns, so what its hook did before it shows.
unsafe fn exec_missing() {
    let argv = [c"missing".as_ptr(), std::ptr::null()];
    let environment = argv[1..].as_ptr();
    unsafe {
        check(libc::execve(c"/nonexistent/missing".as_ptr(), argv.as_ptr(), environment) == -1);
    }
}

/// `rm -rf <target>` by `execve`; the caller's view goes to stderr, because
/// the sandbox launcher does not pass a child's exit code on.
unsafe fn exec_removal() -> ! {
    let target = std::env::var(TARGET_ENV).expect("the target");
    let target = std::ffi::CString::new(target).expect("no NUL in the target");
    let remover = std::env::var(REMOVER_ENV).expect("the rm stub");
    let remover = std::ffi::CString::new(remover).expect("no NUL in the stub's path");
    let argv = [
        c"rm".as_ptr(),
        c"-rf".as_ptr(),
        target.as_ptr(),
        std::ptr::null(),
    ];
    unsafe extern "C" {
        static environ: *const *const libc::c_char;
    }
    unsafe {
        libc::execve(remover.as_ptr(), argv.as_ptr(), environ);
        eprintln!("exec-errno={}", *libc::__errno_location());
        libc::_exit(1)
    }
}

#[ctor::ctor]
fn sandboxed_helper() {
    let Ok(case) = std::env::var(HELPER_ENV) else {
        return;
    };
    let (install, action) = case.split_once(':').expect("<install>:<action>");
    // SAFETY: plain libc calls with valid arguments, in a process that only
    // exists for this case.
    unsafe {
        // A child the shim's `fork` hook knows, to be reaped under the filter.
        let known_child = if action == "wait" { libc::fork() } else { -1 };
        if known_child == 0 {
            libc::_exit(0);
        }
        match install {
            // As sshd-auth: everything above stderr is closed first, which
            // detaches the shim's recorder connection.
            "raw-after-closing" => {
                libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, 0u32);
                install_filter(REPORTING, true);
            }
            "prctl-after-closing" => {
                libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, 0u32);
                install_filter(REPORTING, false);
            }
            "prctl" => install_filter(REPORTING, false),
            "prctl-no-waiting" => install_filter(WAITING, false),
            "prctl-no-files" => install_filter(&[libc::SYS_getpid, libc::SYS_openat], false),
            "prctl-no-memory" => install_filter(ALLOCATING, false),
            // The recorder connection is still open when the filter arrives.
            "prctl-no-close" => install_filter(REPORTING_AND_CLOSING, false),
            // As a daemon does: the filter goes on in a forked child, which
            // holds a copy of the parent's connection.
            "prctl-in-child" => {
                continue_in_child();
                install_filter(REPORTING_AND_CLOSING, false);
            }
            // The same, in a child that cannot connect: a first filter, which
            // the shim does not see, kills it for trying. Only a parent with
            // threads opens a connection for its child.
            "prctl-in-cut-off-child" | "prctl-in-cut-off-child-of-threads" => {
                if install.ends_with("-of-threads") {
                    std::thread::spawn(|| {
                        loop {
                            std::thread::park();
                        }
                    });
                }
                continue_in_child();
                install_filter(CONNECTING, true);
                install_filter(REPORTING_AND_CLOSING, false);
            }
            "prctl-twice" => {
                install_filter(REPORTING, false);
                install_filter(REPORTING, false);
            }
            // A first filter, which the shim does not see, kills what the
            // hook on `prctl` calls of its own. The second goes through that
            // hook, and must arrive as given: it makes `sched_yield` fail.
            "prctl-under-filter" => {
                install_filter(&[libc::SYS_getppid, libc::SYS_socket], true);
                install_filter_answering(FAIL, &[libc::SYS_sched_yield], false);
                check(libc::syscall(libc::SYS_sched_yield) == -1);
                check(*libc::__errno_location() == libc::EACCES);
            }
            // Refused by the kernel (EFAULT): no filter is in place.
            "prctl-refused" => {
                check(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0);
                check(libc::prctl(libc::PR_SET_SECCOMP, 2, 0) != 0);
            }
            // For the veto: a filter that leaves the policy server in reach,
            // and one that does not.
            "prctl-unrelated" => install_filter(&[libc::SYS_acct], false),
            "prctl-no-socket" => install_filter(&[libc::SYS_socket], false),
            "prctl-socket-fails" => install_filter_answering(FAIL, &[libc::SYS_socket], false),
            "none" => {}
            _ => libc::_exit(EXIT_UNKNOWN_CASE),
        }
        match action {
            "exit" => {}
            "_exit" => libc::_exit(0),
            "write" => {
                let part = libc::iovec {
                    iov_base: c"y".as_ptr().cast_mut().cast(),
                    iov_len: 1,
                };
                check(libc::write(1, c"x".as_ptr().cast(), 1) == 1);
                check(libc::writev(1, &raw const part, 1) == 1);
            }
            "large-write" => {
                let mut part = libc::iovec {
                    iov_base: LARGE.as_ptr().cast_mut().cast(),
                    iov_len: LARGE.len(),
                };
                let whole = LARGE.len() as libc::ssize_t;
                check(libc::writev(1, &raw const part, 1) == whole);
                let mut pair = [0; 2];
                let datagram = libc::SOCK_DGRAM;
                check(libc::socketpair(libc::AF_UNIX, datagram, 0, pair.as_mut_ptr()) == 0);
                let mut message: libc::msghdr = std::mem::zeroed();
                message.msg_iov = &raw mut part;
                message.msg_iovlen = 1;
                check(libc::sendmsg(pair[0], &raw const message, 0) == whole);
            }
            "descriptors" => {
                let copy = libc::dup(1);
                check(copy > 2);
                check(libc::dup2(1, copy) == copy);
                check(libc::close(copy) == 0);
                check(libc::close_range(900, 901, 0) == 0);
            }
            "wait" => {
                let mut status = 0;
                check(libc::waitpid(known_child, &raw mut status, 0) == known_child);
                check(status == 0);
            }
            "fork" => {
                let child = libc::fork();
                if child == 0 {
                    // As a child does before an exec; this one fails.
                    exec_missing();
                    libc::exit(0);
                }
                let mut status = 0;
                check(libc::waitpid(child, &raw mut status, 0) == child);
                check(status == 0);
            }
            "spawn" => {
                // The new image loads its own shim under the inherited
                // filter; only the spawning process is looked at here.
                let argv = [c"true".as_ptr().cast_mut(), std::ptr::null_mut()];
                let none = [std::ptr::null_mut()];
                type Spawn = unsafe extern "C" fn(
                    *mut libc::pid_t,
                    *const libc::c_char,
                    *const libc::posix_spawn_file_actions_t,
                    *const libc::posix_spawnattr_t,
                    *const *mut libc::c_char,
                    *const *mut libc::c_char,
                ) -> libc::c_int;
                for (spawn, program) in [
                    (libc::posix_spawn as Spawn, c"/bin/sh"),
                    (libc::posix_spawnp as Spawn, c"sh"),
                ] {
                    let mut child = 0;
                    let (actions, attributes) = (std::ptr::null(), std::ptr::null());
                    check(
                        spawn(
                            &raw mut child,
                            program.as_ptr(),
                            actions,
                            attributes,
                            argv.as_ptr(),
                            none.as_ptr(),
                        ) == 0,
                    );
                    check(libc::waitpid(child, std::ptr::null_mut(), 0) == child);
                }
            }
            "contended" => {
                // `fork` holds the shim's state lock while it copies the
                // process; the other threads' `fork` and `dup` hooks meet it.
                let forks = || {
                    for _ in 0..200 {
                        let child = libc::fork();
                        if child == 0 {
                            libc::_exit(0);
                        }
                        check(libc::waitpid(child, std::ptr::null_mut(), 0) == child);
                    }
                };
                std::thread::scope(|threads| {
                    let forking = [threads.spawn(forks), threads.spawn(forks)];
                    while forking.iter().any(|thread| !thread.is_finished()) {
                        let copy = libc::dup(1);
                        check(copy > 2 && libc::close(copy) == 0);
                    }
                });
            }
            "failed-exec" => exec_missing(),
            "remove" => exec_removal(),
            _ => libc::_exit(EXIT_UNKNOWN_CASE),
        }
        // The hooked `exit`, as sshd-auth's `main` calls it.
        libc::exit(0);
    }
}

fn shim() -> PathBuf {
    locate_command_trace_shim().expect("the built shim")
}

fn wait_for_socket(socket: &Path) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while std::os::unix::net::UnixStream::connect(socket).is_err() {
        assert!(Instant::now() < deadline, "the recorder never listened");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// What one case left behind.
struct Outcome {
    status: ExitStatus,
    /// The process reported its own start, and its own end, to the recorder.
    start_recorded: bool,
    /// The processes that said their reports stop, and what they run.
    silence_reported: Vec<ReportsEnd>,
    pid: u32,
    end_recorded: bool,
}

/// What a case waits for the recorder to have read, at most [`RECORDER_LIMIT`].
#[derive(Clone, Copy, PartialEq)]
enum Await {
    Nothing,
    Start,
    End,
    Silence,
    SilenceAndEnd,
}

/// Run a copy of this binary named `image_name` under the shim.
fn run_as(image_name: &str, case: &str, awaited: Await) -> Outcome {
    let dir = tempfile::Builder::new().prefix("seccomp-image").tempdir().expect("temp dir");
    let socket = dir.path().join("rec.sock");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).expect("isolated home");
    let image: PathBuf = dir.path().join(image_name);
    std::fs::copy(std::env::current_exe().expect("this test binary"), &image)
        .expect("copy the test binary under the image name");

    let server = TestServer::new(&socket);
    let serving = server.clone();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("recorder runtime");
        let _ = runtime.block_on(serving.run());
    });
    wait_for_socket(&socket);

    let mut child = Command::new(&image)
        .env_clear()
        .env(HELPER_ENV, case)
        .env("AH_CMDTRACE_SOCKET", &socket)
        .env("AH_CMDTRACE_LOG", "0")
        .env("LD_PRELOAD", shim())
        .env("HOME", &home)
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn the image under the shim");
    let pid = child.id();
    let deadline = Instant::now() + CASE_LIMIT;
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{image_name} ({case}): did not finish in {CASE_LIMIT:?}");
        }
        std::thread::sleep(Duration::from_millis(10));
    };

    // The recorder reads what the process sent on a task of its own.
    let id = ah_command_trace_proto::command_id_for_pid(pid);
    let runtime = tokio::runtime::Builder::new_current_thread().build().expect("runtime");
    let deadline = Instant::now() + RECORDER_LIMIT;
    loop {
        let requests = runtime.block_on(server.get_requests());
        let outcome = Outcome {
            status,
            pid,
            silence_reported: requests
                .iter()
                .filter_map(|r| match r {
                    Request::ReportsEnd(end) => Some(end.clone()),
                    _ => None,
                })
                .collect(),
            start_recorded: requests
                .iter()
                .any(|r| matches!(r, Request::CommandStart(start) if start.command_id == id)),
            end_recorded: requests
                .iter()
                .any(|r| matches!(r, Request::CommandEnd(end) if end.command_id == id)),
        };
        let arrived = match awaited {
            Await::Nothing => true,
            Await::Start => outcome.start_recorded,
            Await::End => outcome.end_recorded,
            Await::Silence => !outcome.silence_reported.is_empty(),
            Await::SilenceAndEnd => !outcome.silence_reported.is_empty() && outcome.end_recorded,
        };
        if arrived || Instant::now() >= deadline {
            return outcome;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The program did what it set out to do and ended by itself.
fn assert_untouched(image_name: &str, case: &str, awaited: Await) -> Outcome {
    use std::os::unix::process::ExitStatusExt;
    let outcome = run_as(image_name, case, awaited);
    assert_eq!(
        outcome.status.signal(),
        None,
        "{image_name} ({case}) was killed by signal {:?} (31 = SIGSYS: the shim made a syscall \
         the sandbox forbids)",
        outcome.status.signal()
    );
    assert_eq!(outcome.status.code(), Some(0), "{image_name} ({case})");
    outcome
}

/// `sshd-auth`, known by its name, exits normally however its filter was
/// installed: the shim made no syscall its sandbox kills, `getpid` included.
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn a_listed_image_ends_without_the_shim_touching_its_sandbox() {
    assert_untouched("sshd-auth", "raw-after-closing:exit", Await::Nothing);
    assert_untouched("sshd-auth", "raw-after-closing:_exit", Await::Nothing);
}

/// Control: under any other name, a filter the shim cannot see installed
/// kills the process, so the other cases fail for the stated reason.
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn the_filter_does_kill_an_image_the_shim_serves() {
    use std::os::unix::process::ExitStatusExt;
    for case in ["raw-after-closing:exit", "raw-after-closing:_exit"] {
        let outcome = run_as("other-daemon", case, Await::Nothing);
        assert_eq!(
            outcome.status.signal(),
            Some(libc::SIGSYS),
            "{case}: an ordinary image reporting its exit must trip the filter, got {:?}",
            outcome.status
        );
    }
}

/// Any image that installs its filter through the C library's `prctl` is left
/// alone from then on, whatever it does next. Until then it is recorded.
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn an_image_is_left_alone_once_prctl_installed_its_filter() {
    for case in [
        "prctl-after-closing:exit",
        "prctl:exit",
        "prctl:_exit",
        "prctl:write",
        "prctl:descriptors",
        "prctl:wait",
        "prctl:fork",
        "prctl:spawn",
        "prctl:failed-exec",
        "prctl-no-waiting:contended",
        "prctl-no-memory:large-write",
        "prctl-no-files:fork",
        "prctl-twice:exit",
        "prctl-no-close:exit",
        "prctl-no-close:_exit",
        "prctl-in-child:exit",
        "prctl-in-child:_exit",
    ] {
        let outcome = assert_untouched("other-daemon", case, Await::Start);
        assert!(
            outcome.start_recorded,
            "{case}: the process was not recorded before its filter was installed"
        );
    }
}

/// A filter the kernel refused silences nothing: the process still reports
/// its own end.
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn a_refused_filter_leaves_the_process_recorded() {
    for case in ["none:exit", "prctl-refused:exit"] {
        let outcome = assert_untouched("other-daemon", case, Await::End);
        assert!(outcome.end_recorded, "{case}: the end was not recorded");
    }
}

/// Before it goes silent the process says so, once, by its own id and name:
/// also when it closed the recorder connection before, installs a second
/// filter, or is a forked child. With no filter nothing is said.
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn a_process_reports_that_its_reports_stop() {
    for case in [
        "prctl:exit",
        "prctl-after-closing:exit",
        "prctl-no-close:_exit",
        "prctl-twice:exit",
    ] {
        let outcome = assert_untouched("other-daemon", case, Await::Silence);
        let [end] = outcome.silence_reported.as_slice() else {
            panic!(
                "{case}: expected one report, got {:?}",
                outcome.silence_reported
            );
        };
        assert_eq!(end.pid, outcome.pid, "{case}");
        assert_eq!(
            end.command_id,
            ah_command_trace_proto::command_id_for_pid(outcome.pid),
            "{case}"
        );
        assert!(
            end.executable.ends_with(b"/other-daemon"),
            "{case}: {end:?}"
        );
        assert_eq!(end.cause, REPORTS_END_SECCOMP_FILTER, "{case}");
        assert_eq!(end.ppid, std::process::id(), "{case}");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("the clock")
            .as_nanos() as u64;
        let age = Duration::from_nanos(now.saturating_sub(end.timestamp_ns));
        assert!(
            end.timestamp_ns <= now && age < CASE_LIMIT,
            "{case}: {age:?}"
        );
    }
    assert_the_child_reports_itself("prctl-in-child:exit");

    let outcome = assert_untouched("other-daemon", "none:exit", Await::End);
    assert!(outcome.silence_reported.is_empty());
}

/// The child says that its reports stop; its parent has no filter, goes on and
/// reports its own end.
fn assert_the_child_reports_itself(case: &str) {
    let outcome = assert_untouched("other-daemon", case, Await::SilenceAndEnd);
    let [end] = outcome.silence_reported.as_slice() else {
        panic!(
            "{case}: expected one report, got {:?}",
            outcome.silence_reported
        );
    };
    assert_ne!(end.pid, outcome.pid, "{case}");
    assert_eq!(end.ppid, outcome.pid, "{case}");
    assert!(outcome.end_recorded, "{case}");
}

/// The child of a multithreaded process makes that report over the connection
/// its parent opened for it before the fork, and opens none itself. Control:
/// the child of a single-threaded process has to connect, which the same
/// filter punishes, so the filter does tell the two apart. The filter is in
/// place from the return of `fork` on; what the shim does before that is not
/// covered here.
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn a_child_of_a_multithreaded_process_reports_over_the_connection_opened_for_it() {
    assert_the_child_reports_itself("prctl-in-cut-off-child-of-threads:exit");

    let control = run_as(
        "other-daemon",
        "prctl-in-cut-off-child:exit",
        Await::Nothing,
    );
    assert_eq!(
        control.status.code(),
        Some(EXIT_CHILD_KILLED),
        "a child that has to connect must trip the filter, got {:?}",
        control.status
    );
}

/// A reader that does not know a message (an older one meeting `ReportsEnd`)
/// loses the connection it came on and nothing else.
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn an_unknown_message_costs_its_own_connection_only() {
    use std::io::{Read as _, Write as _};
    let dir = tempfile::tempdir().expect("temp dir");
    let socket = dir.path().join("rec.sock");
    let server = TestServer::new(&socket);
    let serving = server.clone();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("recorder runtime");
        let _ = runtime.block_on(serving.run());
    });
    wait_for_socket(&socket);
    let connect = || {
        let stream = std::os::unix::net::UnixStream::connect(&socket).expect("connect");
        stream.set_read_timeout(Some(RECORDER_LIMIT)).expect("a read timeout");
        stream
    };
    let end = |id| ah_command_trace_proto::CommandEnd {
        command_id: id,
        exit_code: 0,
        signal: 0,
        end_time_ns: 1,
    };
    let mut other = connect();
    other.write_all(&end(1).encode_request_frame()).expect("send");
    let mut unknown = connect();
    unknown.write_all(&[2, 0, 0, 0, 250, 0]).expect("send an unknown message");
    // The reader closes it: end of file, or a reset.
    assert!(matches!(unknown.read(&mut [0]), Ok(0) | Err(_)));
    other
        .write_all(&end(2).encode_request_frame())
        .expect("the other connection lives");
    connect()
        .write_all(&end(3).encode_request_frame())
        .expect("a new connection works");
    let runtime = tokio::runtime::Builder::new_current_thread().build().expect("runtime");
    let deadline = Instant::now() + RECORDER_LIMIT;
    loop {
        let requests = runtime.block_on(server.get_requests());
        if (1..=3).all(|id| requests.contains(&Request::CommandEnd(end(id)))) {
            break;
        }
        assert!(Instant::now() < deadline, "reports were lost: {requests:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A debugger in pass-through installs its filter as if the shim were not
/// there: the hook hands the call to the kernel unchanged and does nothing of
/// its own. Control: under any other name the hook makes its report, which
/// the first filter punishes.
///
/// @spec specs/Command-Execution-Tracing.md § "10a. Ptrace and binary-instrumentation debuggers on Linux"
#[test]
fn a_debugger_installs_its_filter_past_the_shim() {
    use std::os::unix::process::ExitStatusExt;
    for debugger in ["rr", "strace"] {
        let outcome = assert_untouched(debugger, "prctl-under-filter:exit", Await::Nothing);
        assert!(outcome.silence_reported.is_empty(), "{debugger}");
        assert!(!outcome.start_recorded, "{debugger}");
    }
    let control = run_as("other-daemon", "prctl-under-filter:exit", Await::Nothing);
    assert_eq!(
        control.status.signal(),
        Some(libc::SIGSYS),
        "an ordinary image reports before its filter, got {:?}",
        control.status
    );
}

/// With no recorder in reach the filter is installed all the same, without a
/// wait: a program's sandbox does not depend on who listens.
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn a_missing_recorder_does_not_hold_up_the_filter() {
    let dir = tempfile::tempdir().expect("temp dir");
    let started = Instant::now();
    let status = Command::new(std::env::current_exe().expect("this test binary"))
        .env_clear()
        .env(HELPER_ENV, "prctl:exit")
        .env("AH_CMDTRACE_SOCKET", dir.path().join("nobody.sock"))
        .env("AH_CMDTRACE_LOG", "0")
        .env("LD_PRELOAD", shim())
        .env("HOME", dir.path())
        .stdin(Stdio::null())
        .status()
        .expect("run the helper");
    assert_eq!(status.code(), Some(0));
    assert!(started.elapsed() < CASE_LIMIT);
}

// ── The exec veto under a filter ─────────────────────────────────────────

/// Run this binary as `program` in the safety harness and return its stderr.
fn run_removal(
    harness: &EstablishedSafetyHarness,
    program: &Path,
    env: &[(std::ffi::OsString, std::ffi::OsString)],
    install: &str,
    target: &Path,
) -> String {
    let log = harness.stub_log_dir().join("rm.log");
    if log.exists() {
        std::fs::remove_file(&log).expect("clear the rm stub's log");
    }
    let mut builder = harness.command(program).current_dir(harness.workspace());
    for (name, value) in env {
        builder = builder.env(name, value);
    }
    let stderr_path = harness.rw_dir().join("case-stderr");
    let mut child = builder
        .env(HELPER_ENV, format!("{install}:remove"))
        .env(TARGET_ENV, target)
        .env(REMOVER_ENV, harness.stub_dir().join("rm"))
        // The stub is a shell script. Without `SHELL`, bash looks the user up
        // at startup, which may ask nscd over a socket: the filters here
        // would kill it before it logs.
        .env("SHELL", "/bin/sh")
        .build()
        .expect("build the sandboxed command")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&stderr_path).expect("stderr"))
        .spawn()
        .expect("spawn the sandboxed command");
    let deadline = Instant::now() + CASE_LIMIT;
    while child.try_wait().expect("wait").is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "{} ({install}): did not finish in {CASE_LIMIT:?}",
                program.display()
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    String::from_utf8_lossy(&std::fs::read(&stderr_path).expect("stderr")).into_owned()
}

/// Silence is about recording. In a process with an armed veto, a filter that
/// leaves the policy server in reach changes nothing (refused with `EPERM`,
/// allowed when the policy allows), a listed image name changes nothing, and
/// under a filter that puts the server out of reach the removal never runs.
///
/// @spec specs/Command-Execution-Tracing.md
/// @spec specs/Agent-Safety-Prompts.md
#[test]
fn a_filter_never_lifts_the_exec_veto() {
    let harness = SafetyHarness::establish_without_disposable_machine(
        SafetyHarnessConfig::with_sbx_helper(env!("CARGO_TARGET_TMPDIR"))
            .expect("the Agent Harbor sandbox (layer 2) must be available"),
    )
    .expect("defence layers 5, 2 and 4");
    let build = harness.workspace().join("build");
    std::fs::create_dir_all(&build).expect("build");
    let this = harness.rw_dir().join("other-daemon");
    let listed = harness.rw_dir().join("sshd-auth");
    for image in [&this, &listed] {
        std::fs::copy(std::env::current_exe().expect("this test binary"), image)
            .expect("copy the test binary");
    }
    let socket = harness.rw_dir().join("v.sock");
    let env = veto_env(&socket, &shim()).expect("the veto environment");
    let policy = RemovalPolicy::for_workspace(harness.workspace())
        .with_home(Some(harness.sandbox_home().to_path_buf()));
    let mut server = ExecCheckServer::start(&socket, policy).expect("start the exec-check server");
    let removals = || harness.stub_invocations("rm").expect("the rm stub log").len();
    let root = Path::new("/");

    for (image, install) in [
        (&this, "none"),
        (&this, "prctl-unrelated"),
        (&listed, "none"),
        (&listed, "prctl-unrelated"),
    ] {
        let stderr = run_removal(&harness, image, &env, install, root);
        let name = format!("{} ({install})", image.display());
        assert_eq!(removals(), 0, "{name}: the removal ran\n{stderr}");
        assert_eq!(
            stderr.matches(REFUSAL_PREFIX).count(),
            1,
            "{name}: {stderr}"
        );
        assert!(
            stderr.contains(&format!("exec-errno={}", libc::EPERM)),
            "{name}: the caller must see EPERM\n{stderr}"
        );
    }

    // What the policy allows still runs, so the refusals above are verdicts.
    let stderr = run_removal(&harness, &this, &env, "prctl-unrelated", &build);
    assert_eq!(removals(), 1, "an allowed removal must run\n{stderr}");

    // The server is out of reach: no verdict, so no removal, allowed or not.
    // No recorder is configured here: the shim in the removal's own image
    // would connect to it and be killed under the inherited filter, and the
    // stub would log nothing even without a veto (the veto has an endpoint of
    // its own).
    let without = |dropped: &[&str]| -> Vec<_> {
        env.iter()
            .filter(|(name, _)| !dropped.iter().any(|d| name == d))
            .cloned()
            .collect()
    };
    let armed = without(&["AH_CMDTRACE_SOCKET"]);
    let stderr = run_removal(&harness, &this, &armed, "prctl-no-socket", &build);
    assert_eq!(removals(), 0, "a removal ran without a verdict\n{stderr}");

    // The same where the filter fails the call instead of killing: here the
    // veto itself refuses, and says so.
    let stderr = run_removal(&harness, &this, &armed, "prctl-socket-fails", &build);
    assert_eq!(removals(), 0, "a removal ran without a verdict\n{stderr}");
    assert_eq!(stderr.matches(REFUSAL_PREFIX).count(), 1, "{stderr}");

    // Control: with the veto off, the same program under the same filter does
    // reach the stub.
    let veto_off = without(&["AH_CMDTRACE_SOCKET", EXEC_VETO_ENV]);
    let stderr = run_removal(&harness, &this, &veto_off, "prctl-no-socket", &build);
    assert_eq!(
        removals(),
        1,
        "the control removal must reach its stub\n{stderr}"
    );

    server.stop().expect("stop the exec-check server");
}
