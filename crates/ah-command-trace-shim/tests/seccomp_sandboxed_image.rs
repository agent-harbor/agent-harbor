// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The shim stays out of OpenSSH's seccomp-sandboxed pre-auth child.
//!
//! Spec: `specs/Command-Execution-Tracing.md` § "9. Images that run under a
//! seccomp filter (Linux)". Issue:
//! `reprobuild-pm/issues/2026-11-13-loopback-sshd-preauth-child-killed-by-sigsys-on-nixos-ci-bare-004.md`.
//!
//! `sshd-auth` (OpenSSH 10) closes every descriptor above 2, then installs a
//! seccomp filter that kills the process on any syscall it did not list. The
//! shim, preloaded into it, used to answer `exit()` by reconnecting to the
//! recorder and describing the process (`getppid`, `socket`, `connect`): the
//! kernel delivered SIGSYS, the monitor saw the child die, and the client saw
//! a reset connection.
//!
//! The case runs **this test binary**, copied to a file named `sshd-auth`,
//! under the shim with a recorder listening. As a constructor (before
//! libtest's `main`, after the shim's own) the copy does what `sshd-auth`
//! does: it closes every descriptor above 2, installs a filter that kills the
//! process on `getppid`, `socket` and `connect`, and calls the hooked `exit`.
//! A second case runs the same program under another name, which proves the
//! filter really kills a process the shim does touch (the test is not
//! vacuous).
//!
//! No mock: real shim, real recorder, real kernel seccomp.

#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ah_command_trace_server::test_utils::TestServer;

const HELPER_ENV: &str = "AH_TEST_SECCOMP_IMAGE_HELPER";
const EXIT_SETUP_FAILED: i32 = 93;
const CASE_LIMIT: Duration = Duration::from_secs(30);

#[ctor::ctor]
fn sandboxed_helper() {
    if std::env::var_os(HELPER_ENV).is_none() {
        return;
    }
    // SAFETY: plain syscalls with valid arguments; the filter is a static
    // array that outlives `seccomp`.
    unsafe {
        // sshd closes everything above stderr before sandboxing, which
        // detaches the shim's recorder connection.
        libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, 0u32);

        let kill = |nr: i64| -> [libc::sock_filter; 2] {
            [
                // if (nr == X) kill; else fall through
                libc::sock_filter {
                    code: 0x15,
                    jt: 0,
                    jf: 1,
                    k: nr as u32,
                }, // BPF_JMP|BPF_JEQ|BPF_K
                libc::sock_filter {
                    code: 0x06,
                    jt: 0,
                    jf: 0,
                    k: 0,
                }, // BPF_RET|BPF_K: KILL_THREAD (SIGSYS)
            ]
        };
        let mut prog: Vec<libc::sock_filter> = vec![
            // A = seccomp_data.nr
            libc::sock_filter {
                code: 0x20,
                jt: 0,
                jf: 0,
                k: 0,
            }, // BPF_LD|BPF_W|BPF_ABS
        ];
        for nr in [libc::SYS_getppid, libc::SYS_socket, libc::SYS_connect] {
            prog.extend(kill(nr));
        }
        // SECCOMP_RET_ALLOW
        prog.push(libc::sock_filter {
            code: 0x06,
            jt: 0,
            jf: 0,
            k: 0x7fff_0000,
        });
        let fprog = libc::sock_fprog {
            len: prog.len() as u16,
            filter: prog.as_mut_ptr(),
        };
        if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
            || libc::prctl(
                libc::PR_SET_SECCOMP,
                2, /* SECCOMP_MODE_FILTER */
                &fprog,
            ) != 0
        {
            libc::_exit(EXIT_SETUP_FAILED);
        }
        // The hooked `exit`, as sshd-auth's `main` calls it.
        libc::exit(0);
    }
}

fn shim() -> String {
    ah_safety_harness::locate_command_trace_shim()
        .expect("the built shim")
        .display()
        .to_string()
}

fn wait_for_socket(socket: &Path) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while std::os::unix::net::UnixStream::connect(socket).is_err() {
        assert!(Instant::now() < deadline, "the recorder never listened");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Run a copy of this binary named `image_name` under the shim; its exit
/// status.
fn run_as(image_name: &str) -> std::process::ExitStatus {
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
        .env(HELPER_ENV, "1")
        .env("AH_CMDTRACE_SOCKET", &socket)
        .env("AH_CMDTRACE_LOG", "0")
        .env("LD_PRELOAD", shim())
        .env("HOME", &home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn the image under the shim");
    let deadline = Instant::now() + CASE_LIMIT;
    loop {
        if let Some(status) = child.try_wait().expect("wait") {
            return status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{image_name}: did not finish in {CASE_LIMIT:?}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The image `sshd-auth` exits normally: the shim made no syscall its
/// sandbox kills.
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn sshd_auth_exits_without_the_shim_touching_its_sandbox() {
    use std::os::unix::process::ExitStatusExt;
    let status = run_as("sshd-auth");
    assert_eq!(
        status.signal(),
        None,
        "sshd-auth was killed by signal {:?} (31 = SIGSYS: the shim made a syscall the \
         sandbox forbids)",
        status.signal()
    );
    assert_eq!(status.code(), Some(0));
}

/// Control: under any other name the same program is killed by the filter,
/// so the case above fails for the reason the issue states, not by luck.
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn the_filter_does_kill_an_image_the_shim_serves() {
    use std::os::unix::process::ExitStatusExt;
    let status = run_as("other-daemon");
    assert_eq!(
        status.signal(),
        Some(libc::SIGSYS),
        "an ordinary image reconnecting at exit must trip the filter, got {status:?}"
    );
}
