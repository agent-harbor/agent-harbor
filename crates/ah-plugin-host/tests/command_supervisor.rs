// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Real fork/setsid fixtures are necessary to test kernel reparenting. Python
//! supplies deterministic TERM resistance without an LLM or a sandbox whose
//! teardown could conceal survivors.
#![cfg(target_os = "linux")]

use std::io::Write;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const FIXTURE: &str = r#"
import os, signal, sys, time
def report():
    with open(sys.argv[1], 'a') as f: f.write(str(os.getpid()) + '\n')
def linger():
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
    report()
    while True: signal.pause()
signal.signal(signal.SIGINT, signal.SIG_IGN)
report()
if os.fork() == 0:
    os.setpgid(0, 0)
    linger()
intermediate = os.fork()
if intermediate == 0:
    os.setsid()
    if os.fork() != 0: os._exit(0)
    linger()
os.waitpid(intermediate, 0)
if len(sys.argv) > 2 and sys.argv[2] == 'internal':
    while len(open(sys.argv[1]).readlines()) != 3: time.sleep(.01)
    for sig in [signal.SIGTERM, signal.SIGHUP, signal.SIGUSR1]:
        signal.signal(sig, signal.SIG_IGN)
        os.killpg(os.getpgrp(), sig)
    with open(sys.argv[1] + '.sent', 'w') as f: f.write('sent')
sys.stdin.read(1)
sys.exit(23)
"#;

#[test]
fn command_supervisor_reaps_detached_descendants() {
    let logs = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("command-supervisor");
    std::fs::create_dir_all(&logs).unwrap();
    for action in ["internal", "term", "force", "root-exit", "ctrl-c"] {
        let temp = tempfile::tempdir().unwrap();
        let pid_file = temp.path().join("pids");
        let log = tempfile::Builder::new()
            .prefix("command-supervisor-")
            .suffix(".log")
            .tempfile_in(&logs)
            .unwrap();
        let (mut log, log_path) = log.keep().unwrap();
        writeln!(log, "action={action}").unwrap();
        let mut supervisor = Command::new(env!("CARGO_BIN_EXE_ah-plugin-host-fixture"))
            .arg(ah_plugin_host::process::command_supervisor::ARGUMENT)
            .args(["python3", "-c", FIXTURE])
            .arg(&pid_file)
            .arg(action)
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(log.try_clone().unwrap())
            .stderr(log.try_clone().unwrap())
            .spawn()
            .unwrap();
        let mut unrelated = Command::new("sleep").arg("60").spawn().unwrap();
        let pids = || {
            std::fs::read_to_string(&pid_file)
                .unwrap_or_default()
                .lines()
                .filter_map(|line| line.parse::<i32>().ok())
                .collect::<Vec<_>>()
        };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while pids().len() != 3 {
                assert!(
                    Instant::now() < deadline,
                    "fixture readiness: {action}; log={}",
                    log_path.display()
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            writeln!(log, "pids={:?}", pids()).unwrap();
            if action == "internal" {
                while !pid_file.with_extension("sent").exists() {
                    assert!(Instant::now() < deadline, "internal signal readiness");
                    std::thread::sleep(Duration::from_millis(10));
                }
                std::thread::sleep(Duration::from_secs(3));
                assert!(
                    supervisor.try_wait().unwrap().is_none(),
                    "internal group signal killed supervisor; log={}",
                    log_path.display()
                );
                supervisor.stdin.as_mut().unwrap().write_all(b"x").unwrap();
            } else if action == "root-exit" {
                supervisor.stdin.as_mut().unwrap().write_all(b"x").unwrap();
            } else {
                if action == "ctrl-c" {
                    unsafe {
                        libc::kill(-(supervisor.id() as i32), libc::SIGINT);
                    }
                }
                unsafe {
                    libc::kill(
                        supervisor.id() as i32,
                        if action == "force" {
                            libc::SIGUSR1
                        } else {
                            libc::SIGTERM
                        },
                    );
                }
            }
            loop {
                if let Some(status) = supervisor.try_wait().unwrap() {
                    let expected = if action == "root-exit" || action == "internal" {
                        23
                    } else if action == "force" {
                        137
                    } else {
                        143
                    };
                    assert_eq!(
                        status.code(),
                        Some(expected),
                        "action={action}; log={}",
                        log_path.display()
                    );
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "supervisor did not finish: {action}; log={}",
                    log_path.display()
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            for pid in pids() {
                assert!(
                    !std::path::Path::new(&format!("/proc/{pid}")).exists(),
                    "descendant {pid} survived or was not reaped: {action}; log={}",
                    log_path.display()
                );
            }
            assert!(
                unrelated.try_wait().unwrap().is_none(),
                "supervisor killed a neighbour"
            );
        }));
        for pid in pids() {
            cleanup_fixture(pid);
        }
        let _ = supervisor.kill();
        let _ = supervisor.wait();
        let _ = unrelated.kill();
        let _ = unrelated.wait();
        if let Err(error) = result {
            std::panic::resume_unwind(error);
        }
    }
}

// Pin before inspecting the fixture marker: never signal a recycled PID.
fn cleanup_fixture(pid: i32) {
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) } as i32;
    if fd < 0 {
        return;
    }
    if std::fs::read(format!("/proc/{pid}/cmdline"))
        .is_ok_and(|args| args.windows(FIXTURE.len()).any(|part| part == FIXTURE.as_bytes()))
    {
        unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                fd,
                libc::SIGKILL,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            );
        }
    }
    unsafe {
        libc::close(fd);
    }
}

/// A real seccomp filter injects EPERM at the signal syscalls, reproducing an
/// unkillable descendant without a privileged setuid helper or a D-state task.
/// Only this fixture's supervisor inherits the filter; the test can clean up.
#[test]
fn command_supervisor_bounds_unkillable_retirement() {
    unkillable_retirement(true);
    unkillable_retirement(false);
}

fn unkillable_retirement(root_exits: bool) {
    let logs = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("command-supervisor");
    std::fs::create_dir_all(&logs).unwrap();
    let temp = tempfile::tempdir_in(&logs).unwrap();
    let pid_file = temp.path().join("pids");
    let (log, log_path) = tempfile::Builder::new()
        .prefix("unkillable-")
        .suffix(".log")
        .tempfile_in(&logs)
        .unwrap()
        .keep()
        .unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_ah-plugin-host-fixture"));
    command
        .arg(ah_proc_contain::command_supervisor::ARGUMENT)
        .args(["python3", "-c", FIXTURE])
        .arg(&pid_file)
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(log.try_clone().unwrap())
        .stderr(log);
    unsafe {
        command.pre_exec(|| {
            // Load seccomp_data.nr; deny kill and pidfd_send_signal, allow all
            // other syscalls. No architecture-dependent argument offsets.
            let filter = [
                libc::sock_filter {
                    code: 0x20,
                    jt: 0,
                    jf: 0,
                    k: 0,
                },
                libc::sock_filter {
                    code: 0x15,
                    jt: 1,
                    jf: 0,
                    k: libc::SYS_kill as u32,
                },
                libc::sock_filter {
                    code: 0x15,
                    jt: 0,
                    jf: 1,
                    k: libc::SYS_pidfd_send_signal as u32,
                },
                libc::sock_filter {
                    code: 0x06,
                    jt: 0,
                    jf: 0,
                    k: 0x00050000 | libc::EPERM as u32,
                },
                libc::sock_filter {
                    code: 0x06,
                    jt: 0,
                    jf: 0,
                    k: 0x7fff0000,
                },
            ];
            let program = libc::sock_fprog {
                len: filter.len() as _,
                filter: filter.as_ptr().cast_mut(),
            };
            if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == -1
                || libc::prctl(libc::PR_SET_SECCOMP, 2, &program) == -1
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut supervisor = command.spawn().unwrap();
    let pids = || {
        std::fs::read_to_string(&pid_file)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.parse::<i32>().ok())
            .collect::<Vec<_>>()
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while pids().len() != 3 {
            assert!(
                Instant::now() < deadline,
                "readiness; log={}",
                log_path.display()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        if root_exits {
            supervisor.stdin.as_mut().unwrap().write_all(b"x").unwrap();
        } else {
            unsafe {
                libc::kill(supervisor.id() as i32, libc::SIGUSR1);
            }
        }
        let started = Instant::now();
        let status = loop {
            if let Some(status) = supervisor.try_wait().unwrap() {
                break status;
            }
            assert!(
                started.elapsed() < Duration::from_secs(7),
                "retirement unbounded; log={}",
                log_path.display()
            );
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(status.code(), Some(if root_exits { 23 } else { 1 }));
        assert!(started.elapsed() >= Duration::from_secs(if root_exits { 4 } else { 2 }));
        let diagnostic = std::fs::read_to_string(&log_path).unwrap();
        assert!(
            diagnostic.contains("retirement deadline expired"),
            "{diagnostic}"
        );
        for pid in pids().into_iter().skip(usize::from(root_exits)) {
            assert!(
                diagnostic.contains(&pid.to_string()),
                "missing survivor {pid}: {diagnostic}"
            );
        }
    }));
    for pid in pids() {
        cleanup_fixture(pid);
    }
    let _ = supervisor.kill();
    let _ = supervisor.wait();
    if let Err(error) = result {
        std::panic::resume_unwind(error);
    }
}

/// What a subprocess-driven assertion must say when it fails.
///
/// CAREFUL: every test here captures a driver's output and writes it to a
/// file under `CARGO_TARGET_TMPDIR`, then names only that PATH in its panic.
/// On a developer's machine that is enough -- the file is right there. In CI
/// it is not: the runner's target directory is never collected as an
/// artifact, and the file is gone by the time anyone reads the log. A real
/// failure of `command_supervisor_retires_tree_on_terminal_hangup` on the
/// promotion gate was therefore undiagnosable -- the panic read
/// `log=/var/lib/github-runner-work/.../hangup-quNIua.log` and nothing else.
/// So keep writing the file, AND put the output in the message.
fn diagnosis(path: &std::path::Path, output: &std::process::Output) -> String {
    /// The last `LIMIT` lines of one stream, so a driver that prints a lot
    /// still fits in a CI log without burying the end, which is where the
    /// assertion that failed is.
    fn tail(label: &str, bytes: &[u8]) -> String {
        const LIMIT: usize = 40;
        let text = String::from_utf8_lossy(bytes);
        let lines: Vec<&str> = text.trim_end().lines().collect();
        if lines.is_empty() {
            return format!("\n--- {label}: empty");
        }
        let kept = lines.len().saturating_sub(LIMIT);
        let elided = if kept > 0 {
            format!(" (last {LIMIT} of {} lines)", lines.len())
        } else {
            String::new()
        };
        format!("\n--- {label}{elided}:\n{}", lines[kept..].join("\n"))
    }
    format!(
        "status={} log={}{}{}",
        output.status,
        path.display(),
        tail("stdout", &output.stdout),
        tail("stderr", &output.stderr)
    )
}

#[test]
fn command_supervisor_reexec_survives_unlinked_image() {
    let logs = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("command-supervisor");
    std::fs::create_dir_all(&logs).unwrap();
    let temp = tempfile::tempdir_in(&logs).unwrap();
    let executable = temp.path().join("upgraded-image");
    std::fs::copy(env!("CARGO_BIN_EXE_ah-plugin-host-fixture"), &executable).unwrap();
    let output = Command::new(&executable)
        .arg("--test-deleted-supervisor-image")
        .output()
        .unwrap();
    let (mut log, path) = tempfile::Builder::new()
        .prefix("upgrade-")
        .suffix(".log")
        .tempfile_in(&logs)
        .unwrap()
        .keep()
        .unwrap();
    log.write_all(&output.stderr).unwrap();
    assert_eq!(
        output.status.code(),
        Some(27),
        "{}",
        diagnosis(&path, &output)
    );
    assert!(!executable.exists());
}

/// A controlling PTY exercises terminal-generated Ctrl-C and foreground job
/// control, not merely kill(SIGINT). Python is only the terminal driver and
/// the deterministic agent; both run as real OS processes.
#[test]
fn command_supervisor_preserves_pty_job_control_and_sleeps_when_idle() {
    let script = r#"
import os, pty, signal, subprocess, sys, time, select
agent = '''
import os, signal, sys
assert os.tcgetpgrp(0) == os.getpgrp()
def interrupt(*_):
    print('INTERRUPTED', flush=True)
signal.signal(signal.SIGINT, interrupt)
signal.signal(signal.SIGTTOU, signal.SIG_IGN)
print('READY', flush=True)
for line in sys.stdin:
    if line.strip() == 'quit': sys.exit(29)
    if line.strip() == 'job':
        r, w = os.pipe()
        job = os.fork()
        if job == 0:
            os.close(r)
            os.setpgid(0, 0)
            signal.signal(signal.SIGINT, lambda *_: sys.exit(42))
            os.write(w, b'x')
            signal.pause()
            sys.exit(99)
        os.close(w)
        os.read(r, 1)
        os.close(r)
        os.tcsetpgrp(0, job)
        print('JOB READY', flush=True)
        _, status = os.waitpid(job, 0)
        os.tcsetpgrp(0, os.getpgrp())
        print('JOB EXIT', os.waitstatus_to_exitcode(status), flush=True)
'''
pid, master = pty.fork()
if pid == 0:
    os.execv(sys.argv[1], [sys.argv[1], '__ah-supervise-command-tree', 'python3', '-c', agent])
def read_until(marker):
    output = b''
    deadline = time.monotonic() + 5
    while marker not in output:
        assert time.monotonic() < deadline, (marker, output)
        if select.select([master], [], [], .1)[0]: output += os.read(master, 4096)
    print(repr(output), flush=True)
def switches():
    with open('/proc/%d/status' % pid) as f:
        return int(next(line.split()[1] for line in f if line.startswith('voluntary_ctxt_switches:')))
reaped = False
job_fd = None
try:
    read_until(b'READY')
    before = switches()
    time.sleep(.5)
    after = switches()
    assert after - before <= 5, ('supervisor busy polls', before, after)
    os.write(master, b'\x03')
    read_until(b'INTERRUPTED')
    assert os.tcgetpgrp(master) == pid
    os.write(master, b'job\n')
    read_until(b'JOB READY')
    assert os.tcgetpgrp(master) != pid, 'foreground job handoff failed'
    job_fd = os.pidfd_open(os.tcgetpgrp(master))
    os.write(master, b'\x03')
    read_until(b'JOB EXIT 42')
    assert os.tcgetpgrp(master) == pid, 'foreground group was not restored'
    # Stop and resume the foreground job exactly as an interactive shell does.
    os.killpg(pid, signal.SIGSTOP)
    time.sleep(.05)
    os.killpg(pid, signal.SIGCONT)
    os.write(master, b'quit\n')
    deadline = time.monotonic() + 5
    while True:
        got, status = os.waitpid(pid, os.WNOHANG)
        if got:
            reaped = True
            break
        assert time.monotonic() < deadline, 'supervisor did not exit'
        time.sleep(.02)
    assert os.waitstatus_to_exitcode(status) == 29, status
finally:
    if job_fd is not None:
        try: signal.pidfd_send_signal(job_fd, signal.SIGKILL)
        except ProcessLookupError: pass
        os.close(job_fd)
    if not reaped:
        try: os.killpg(pid, signal.SIGKILL)
        except ProcessLookupError: pass
    try: os.waitpid(pid, 0)
    except ChildProcessError: pass
    os.close(master)
"#;
    let output = Command::new("python3")
        .args(["-c", script, env!("CARGO_BIN_EXE_ah-plugin-host-fixture")])
        .output()
        .unwrap();
    let logs = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("command-supervisor");
    std::fs::create_dir_all(&logs).unwrap();
    let (mut log, path) = tempfile::Builder::new()
        .prefix("job-control-")
        .suffix(".log")
        .tempfile_in(&logs)
        .unwrap()
        .keep()
        .unwrap();
    log.write_all(&output.stdout).unwrap();
    log.write_all(&output.stderr).unwrap();
    assert!(output.status.success(), "{}", diagnosis(&path, &output));
}

/// Closing the PTY master is a kernel hangup (no sending process). The
/// supervisor must accept it even though it authenticates TERM/HUP/USR1
/// senders, and retire a hangup-ignoring agent and its detached descendant.
#[test]
fn command_supervisor_retires_tree_on_terminal_hangup() {
    let script = r#"
import os, pty, signal, sys, time
agent = '''
import os, signal, sys
signal.signal(signal.SIGHUP, signal.SIG_IGN)
if os.fork() == 0:
    os.setsid()
    if os.fork() != 0: os._exit(0)
    signal.signal(signal.SIGHUP, signal.SIG_IGN)
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
    with open(sys.argv[1], 'a') as f: f.write(str(os.getpid()) + '\\n')
    while True: signal.pause()
with open(sys.argv[1], 'a') as f: f.write(str(os.getpid()) + '\\n')
print('READY', flush=True)
while True: signal.pause()
'''
pids_path = sys.argv[2]
pid, master = pty.fork()
if pid == 0:
    os.execv(sys.argv[1], [sys.argv[1], '__ah-supervise-command-tree', 'python3', '-c', agent, pids_path])
def pids():
    try:
        with open(pids_path) as f: return [int(line) for line in f if line.strip()]
    except FileNotFoundError: return []
reaped = False
try:
    deadline = time.monotonic() + 5
    while len(pids()) != 2:
        assert time.monotonic() < deadline, 'agent readiness'
        time.sleep(.02)
    print('pids', pids(), flush=True)
    os.close(master)
    master = None
    deadline = time.monotonic() + 6
    while True:
        got, status = os.waitpid(pid, os.WNOHANG)
        if got:
            reaped = True
            break
        assert time.monotonic() < deadline, 'supervisor ignored the terminal hangup'
        time.sleep(.02)
    print('status', os.waitstatus_to_exitcode(status), flush=True)
    assert os.waitstatus_to_exitcode(status) == 128 + signal.SIGKILL, status
    for survivor in pids():
        assert not os.path.exists('/proc/%d' % survivor), ('survivor', survivor)
finally:
    if master is not None: os.close(master)
    if not reaped:
        try: os.kill(pid, signal.SIGKILL)
        except ProcessLookupError: pass
        os.waitpid(pid, 0)
    for leftover in pids():
        try:
            fd = os.pidfd_open(leftover)
        except ProcessLookupError:
            continue
        try:
            with open('/proc/%d/cmdline' % leftover, 'rb') as f:
                if agent.encode() in f.read(): signal.pidfd_send_signal(fd, signal.SIGKILL)
        except (FileNotFoundError, ProcessLookupError): pass
        os.close(fd)
"#;
    let temp = tempfile::tempdir().unwrap();
    let output = Command::new("python3")
        .args(["-c", script, env!("CARGO_BIN_EXE_ah-plugin-host-fixture")])
        .arg(temp.path().join("pids"))
        .output()
        .unwrap();
    let logs = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("command-supervisor");
    std::fs::create_dir_all(&logs).unwrap();
    let (mut log, path) = tempfile::Builder::new()
        .prefix("hangup-")
        .suffix(".log")
        .tempfile_in(&logs)
        .unwrap()
        .keep()
        .unwrap();
    log.write_all(&output.stdout).unwrap();
    log.write_all(&output.stderr).unwrap();
    assert!(output.status.success(), "{}", diagnosis(&path, &output));
}

/// A command that cannot be started is named, and the supervisor exits as a
/// shell would: 127 when it is not found, 126 when it is not executable.
#[test]
fn command_supervisor_names_a_command_it_cannot_start() {
    let temp = tempfile::tempdir().unwrap();
    let not_executable = temp.path().join("not-executable");
    std::fs::write(&not_executable, "#!/bin/sh\nexit 0\n").unwrap();
    for (program, expected) in [
        (
            std::ffi::OsString::from("ah-test-no-such-program-for-the-supervisor"),
            127,
        ),
        (not_executable.into_os_string(), 126),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_ah-plugin-host-fixture"))
            .arg(ah_proc_contain::command_supervisor::ARGUMENT)
            .arg(&program)
            .arg("argument")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.code(),
            Some(expected),
            "{program:?}: {stderr}"
        );
        assert!(
            stderr.contains(&*program.to_string_lossy()),
            "the diagnostic names {program:?}: {stderr}"
        );
    }
}

/// `si_pid` is the sender's claim for a queued signal (`rt_sigqueueinfo`,
/// `si_code` SI_QUEUE): any process may queue a TERM naming the
/// supervisor's parent. Only a `kill(2)` from the parent (SI_USER), whose
/// `si_pid` the kernel fills in, may retire the tree.
#[test]
fn command_supervisor_ignores_a_queued_signal_that_claims_the_parent() {
    let mut supervisor = Command::new(env!("CARGO_BIN_EXE_ah-plugin-host-fixture"))
        .arg(ah_proc_contain::command_supervisor::ARGUMENT)
        .args(["sleep", "60"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let supervisor_pid = supervisor.id() as i32;
    let me = std::process::id() as i32;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // The supervisor defers its lifecycle signals before it starts the
        // command: once the command runs, it is listening.
        let deadline = Instant::now() + Duration::from_secs(10);
        while std::fs::read_to_string(format!(
            "/proc/{supervisor_pid}/task/{supervisor_pid}/children"
        ))
        .unwrap_or_default()
        .trim()
        .is_empty()
        {
            assert!(Instant::now() < deadline, "supervisor readiness");
            std::thread::sleep(Duration::from_millis(10));
        }
        // The forger is a separate process: a queued signal from the parent
        // itself would not be a forgery.
        let forger = unsafe { libc::fork() };
        assert!(forger >= 0);
        if forger == 0 {
            unsafe {
                let mut info: libc::siginfo_t = std::mem::zeroed();
                info.si_signo = libc::SIGTERM;
                info.si_code = libc::SI_QUEUE;
                // si_pid and si_uid follow the three leading ints.
                let fields = (&mut info as *mut libc::siginfo_t).cast::<i32>();
                *fields.add(4) = me;
                *fields.add(5) = libc::getuid() as i32;
                let sent = libc::syscall(
                    libc::SYS_rt_sigqueueinfo,
                    supervisor_pid,
                    libc::SIGTERM,
                    &info,
                );
                libc::_exit(if sent == 0 { 0 } else { 1 });
            }
        }
        let mut status = 0;
        assert_eq!(unsafe { libc::waitpid(forger, &mut status, 0) }, forger);
        assert!(
            libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0,
            "the forged signal was queued"
        );
        std::thread::sleep(Duration::from_secs(3));
        assert!(
            supervisor.try_wait().unwrap().is_none(),
            "a queued TERM claiming the parent retired the tree"
        );
        unsafe { libc::kill(supervisor_pid, libc::SIGTERM) };
        let deadline = Instant::now() + Duration::from_secs(10);
        let status = loop {
            if let Some(status) = supervisor.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "the parent's TERM was refused");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(status.code(), Some(143));
    }));
    let _ = supervisor.kill();
    let _ = supervisor.wait();
    if let Err(error) = result {
        std::panic::resume_unwind(error);
    }
}

/// A supervisor started with `SIGHUP` and `SIGINT` ignored (`nohup`, a
/// background job of a non-interactive shell) gives the command exactly that:
/// both stay ignored in it. And an ignored `SIGHUP` is not a request to
/// retire the tree, even from the parent.
#[test]
fn command_supervisor_keeps_inherited_ignored_signals_ignored() {
    use std::io::BufRead;
    let mut command = Command::new(env!("CARGO_BIN_EXE_ah-plugin-host-fixture"));
    command
        .arg(ah_proc_contain::command_supervisor::ARGUMENT)
        .args(["sh", "-c", "grep SigIgn /proc/self/status; exec sleep 60"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    unsafe {
        command.pre_exec(|| {
            for signal in [libc::SIGHUP, libc::SIGINT] {
                if libc::signal(signal, libc::SIG_IGN) == libc::SIG_ERR {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    let mut supervisor = command.spawn().unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut line = String::new();
        std::io::BufReader::new(supervisor.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let ignored = u64::from_str_radix(line.trim().trim_start_matches("SigIgn:").trim(), 16)
            .unwrap_or_else(|error| panic!("{line:?}: {error}"));
        let bit = |signal: libc::c_int| ignored & (1 << (signal - 1)) != 0;
        assert!(
            bit(libc::SIGHUP),
            "SIGHUP no longer ignored in the command: {line}"
        );
        assert!(
            bit(libc::SIGINT),
            "SIGINT no longer ignored in the command: {line}"
        );
        unsafe { libc::kill(supervisor.id() as i32, libc::SIGHUP) };
        std::thread::sleep(Duration::from_secs(3));
        assert!(
            supervisor.try_wait().unwrap().is_none(),
            "an ignored SIGHUP retired the tree"
        );
        unsafe { libc::kill(supervisor.id() as i32, libc::SIGTERM) };
        let deadline = Instant::now() + Duration::from_secs(10);
        let status = loop {
            if let Some(status) = supervisor.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "TERM did not retire the tree");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(status.code(), Some(143));
    }));
    let _ = supervisor.kill();
    let _ = supervisor.wait();
    if let Err(error) = result {
        std::panic::resume_unwind(error);
    }
}
