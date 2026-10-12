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
import os, signal, sys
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
sys.stdin.read(1)
"#;

#[test]
fn command_supervisor_reaps_detached_descendants() {
    for action in ["term", "force", "root-exit", "ctrl-c"] {
        let temp = tempfile::tempdir().unwrap();
        let pid_file = temp.path().join("pids");
        let log = tempfile::Builder::new()
            .prefix("command-supervisor-")
            .suffix(".log")
            .tempfile()
            .unwrap();
        let (mut log, log_path) = log.keep().unwrap();
        writeln!(log, "action={action}").unwrap();
        let mut supervisor = Command::new(env!("CARGO_BIN_EXE_ah-plugin-host-fixture"))
            .arg(ah_plugin_host::process::command_supervisor::ARGUMENT)
            .args(["python3", "-c", FIXTURE])
            .arg(&pid_file)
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
            if action == "root-exit" {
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
                if supervisor.try_wait().unwrap().is_some() {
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
