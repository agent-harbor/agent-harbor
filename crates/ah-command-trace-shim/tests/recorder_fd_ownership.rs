// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The shim never writes into a descriptor it no longer owns.
//!
//! Spec: `specs/Command-Execution-Tracing.md` § "2. Fail-Open Connection
//! Strategy". Issue:
//! `issues/2026-11-04-the-command-trace-shim-writes-trace-frames-into-a-reused-fd-corrupting-ssh-sessions.org`.
//!
//! `ssh` calls `closefrom(STDERR_FILENO + 1)` at the top of `main`, which
//! closes the recorder connection the shim opened in its constructor, and its
//! TCP socket to the server then reuses that descriptor number. Every traced
//! event after that (a write to stdout, the exit) used to be written as a
//! length-prefixed trace frame into the encrypted stream.
//!
//! Each case runs **this test binary** as the program under the shim. The
//! helper is a constructor (below), so it runs single-threaded before
//! libtest's `main`, like the top of a C program's `main`: it finds the
//! recorder connection, closes it the way the case says, connects a TCP
//! socket to the test, puts that socket at the recorder's old descriptor
//! number with a raw `dup3` the shim cannot see, writes to stdout, sends a
//! known payload over the socket and exits. The test then asserts that the
//! socket's peer received exactly the payload, and that the stdout line still
//! reached the recorder.

#![cfg(target_os = "linux")]

use std::io::Read;
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ah_command_trace_proto::Request;
use ah_command_trace_server::test_utils::TestServer;

/// Selects the helper and how it closes the recorder connection.
const HELPER_ENV: &str = "AH_TEST_FD_OWNERSHIP_HELPER";
/// The test's TCP listener, which the helper connects to.
const PEER_ENV: &str = "AH_TEST_FD_OWNERSHIP_PEER";

/// What the helper writes to stdout once the recorder fd is gone.
const STDOUT_MARKER: &[u8] = b"fd-ownership: stdout after the recorder fd was closed\n";

/// What the helper sends over its own socket. Anything else the peer reads is
/// a byte the shim injected.
fn payload() -> Vec<u8> {
    let mut payload = b"fd-ownership payload:".to_vec();
    payload.extend(0u8..=255);
    payload
}

/// Exit codes the helper reports a failed precondition with, so the test can
/// tell "the shim never connected" from "the shim corrupted the socket".
const EXIT_NO_RECORDER_FD: i32 = 91;
const EXIT_BAD_ENV: i32 = 92;
const EXIT_SETUP_FAILED: i32 = 93;

const CASE_LIMIT: Duration = Duration::from_secs(30);

#[ctor::ctor]
fn fd_ownership_helper() {
    let Some(mode) = std::env::var_os(HELPER_ENV) else {
        return;
    };
    let code = helper::run(&mode.to_string_lossy());
    // SAFETY: ends the helper process; `exit` is the hooked libc call, so the
    // shim reports this process's end exactly as it would a real program's.
    unsafe { libc::exit(code) };
}

mod helper {
    use super::*;
    use std::os::fd::IntoRawFd;
    use std::os::unix::ffi::OsStrExt;

    extern "C" {
        /// glibc 2.34+. Declared here because the `libc` crate does not bind
        /// them for Linux.
        fn closefrom(lowfd: libc::c_int);
        fn close_range(first: libc::c_uint, last: libc::c_uint, flags: libc::c_int) -> libc::c_int;
    }

    pub(super) fn run(mode: &str) -> i32 {
        let (Some(socket), Some(peer)) = (
            std::env::var_os("AH_CMDTRACE_SOCKET"),
            std::env::var(PEER_ENV).ok().and_then(|p| p.parse::<SocketAddr>().ok()),
        ) else {
            return EXIT_BAD_ENV;
        };
        let Some(recorder_fd) = recorder_fd(Path::new(&socket)) else {
            return EXIT_NO_RECORDER_FD;
        };

        let Ok(stream) = std::net::TcpStream::connect(peer) else {
            return EXIT_SETUP_FAILED;
        };
        let mut socket_fd = stream.into_raw_fd();

        // SAFETY: raw descriptor operations on descriptors this process owns.
        unsafe {
            match mode {
                // What ssh does: glibc's closefrom is close_range(2) under the
                // hood; this is the syscall, which no hook sees.
                "close_range" => {
                    socket_fd = park_below_3(socket_fd);
                    libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, 0u32);
                }
                // The C library's wrapper, which reaches the shim's hook.
                "close_range_libc" => {
                    socket_fd = park_below_3(socket_fd);
                    if close_range(3, libc::c_uint::MAX, 0) != 0 {
                        return EXIT_SETUP_FAILED;
                    }
                }
                "closefrom" => {
                    socket_fd = park_below_3(socket_fd);
                    closefrom(3);
                }
                "close" => {
                    libc::close(recorder_fd);
                }
                // The program puts its own socket over the live recorder fd.
                "dup2" => {
                    if libc::dup2(socket_fd, recorder_fd) != recorder_fd {
                        return EXIT_SETUP_FAILED;
                    }
                    libc::syscall(libc::SYS_close, socket_fd);
                    socket_fd = recorder_fd;
                }
                _ => return EXIT_BAD_ENV,
            }
            // The worst case: the program's socket now has the recorder's old
            // number, and the shim was not told (a raw dup3, not the hook).
            if socket_fd != recorder_fd {
                if libc::syscall(libc::SYS_dup3, socket_fd, recorder_fd, 0) < 0 {
                    return EXIT_SETUP_FAILED;
                }
                libc::syscall(libc::SYS_close, socket_fd);
            }

            if !write_all(1, STDOUT_MARKER) || !write_all(recorder_fd, &payload()) {
                return EXIT_SETUP_FAILED;
            }
        }
        0
    }

    /// Keep the TCP socket out of `[3, ∞)`, which the close modes close like
    /// ssh does: at descriptor 0, whose stdin (`/dev/null`) the helper does
    /// not need.
    unsafe fn park_below_3(socket_fd: i32) -> i32 {
        if socket_fd < 3 {
            return socket_fd;
        }
        libc::syscall(libc::SYS_dup3, socket_fd, 0, 0);
        libc::syscall(libc::SYS_close, socket_fd);
        0
    }

    /// The descriptor connected to the recorder's socket, found by its peer
    /// address.
    fn recorder_fd(socket: &Path) -> Option<i32> {
        let entries = std::fs::read_dir("/proc/self/fd").ok()?;
        let fds: Vec<i32> = entries
            .flatten()
            .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
            .collect();
        fds.into_iter().find(|&fd| fd > 2 && peer_path(fd).as_deref() == Some(socket))
    }

    fn peer_path(fd: i32) -> Option<PathBuf> {
        // SAFETY: getpeername into a zeroed sockaddr_un of the right size.
        unsafe {
            let mut addr: libc::sockaddr_un = std::mem::zeroed();
            let mut len = std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t;
            if libc::getpeername(fd, &mut addr as *mut _ as *mut libc::sockaddr, &mut len) != 0
                || addr.sun_family != libc::AF_UNIX as libc::sa_family_t
            {
                return None;
            }
            // `c_char` is `i8` on some targets and `u8` on others (Linux
            // aarch64), where `c as u8` is an `unnecessary_cast` lint error;
            // `to_ne_bytes` gives the byte on both.
            let bytes: Vec<u8> = addr
                .sun_path
                .iter()
                .take_while(|&&c| c != 0)
                .map(|&c| c.to_ne_bytes()[0])
                .collect();
            Some(PathBuf::from(std::ffi::OsStr::from_bytes(&bytes)))
        }
    }

    /// `write(2)` through the hooked libc entry point, as the program would.
    unsafe fn write_all(fd: i32, mut buf: &[u8]) -> bool {
        while !buf.is_empty() {
            let n = libc::write(fd, buf.as_ptr() as *const libc::c_void, buf.len());
            if n <= 0 {
                return false;
            }
            buf = &buf[n as usize..];
        }
        true
    }
}

/// What one case observed.
struct CaseOutcome {
    exit_code: Option<i32>,
    peer_received: Vec<u8>,
    stderr: String,
    recorded_stdout: Vec<u8>,
}

fn run_case(mode: &str) -> CaseOutcome {
    let shim = ah_safety_harness::locate_command_trace_shim().expect("the built shim");
    let dir = tempfile::Builder::new().prefix("fdown").tempdir().expect("temp dir");
    let socket = dir.path().join("rec.sock");
    assert!(
        socket.as_os_str().len() < 100,
        "socket path too long for sun_path: {}",
        socket.display()
    );
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).expect("isolated home");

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

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind the peer");
    let peer = listener.local_addr().expect("peer address");
    let stderr_path = dir.path().join("stderr");

    let mut child = Command::new(std::env::current_exe().expect("this test binary"))
        .env_clear()
        .env(HELPER_ENV, mode)
        .env(PEER_ENV, peer.to_string())
        .env("AH_CMDTRACE_SOCKET", &socket)
        .env("AH_CMDTRACE_LOG", "0")
        .env("LD_PRELOAD", &shim)
        .env("HOME", &home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&stderr_path).expect("stderr file"))
        .spawn()
        .expect("spawn the helper under the shim");

    let deadline = Instant::now() + CASE_LIMIT;
    listener.set_nonblocking(true).expect("nonblocking listener");
    let mut peer_received = Vec::new();
    let mut exit_code = None;
    loop {
        match listener.accept() {
            Ok((mut stream, _)) => {
                stream.set_nonblocking(false).expect("blocking stream");
                stream
                    .set_read_timeout(Some(deadline.saturating_duration_since(Instant::now())))
                    .expect("read timeout");
                let _ = stream.read_to_end(&mut peer_received);
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if let Some(status) = child.try_wait().expect("wait") {
                    exit_code = status.code();
                    break;
                }
                assert!(Instant::now() < deadline, "the helper never connected");
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => panic!("accept: {e}"),
        }
    }
    if exit_code.is_none() {
        loop {
            if let Some(status) = child.try_wait().expect("wait") {
                exit_code = status.code();
                break;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    // The recorder handles each connection asynchronously; give the chunk a
    // bounded moment to land.
    let runtime = tokio::runtime::Builder::new_current_thread().build().expect("runtime");
    let recorded_deadline = Instant::now() + Duration::from_secs(10);
    let recorded_stdout = loop {
        let stdout: Vec<u8> = runtime
            .block_on(server.get_requests())
            .into_iter()
            .filter_map(|request| match request {
                Request::CommandChunk(chunk) if chunk.stream_type == 0 => Some(chunk.data),
                _ => None,
            })
            .flatten()
            .collect();
        if contains(&stdout, STDOUT_MARKER) || Instant::now() >= recorded_deadline {
            break stdout;
        }
        std::thread::sleep(Duration::from_millis(20));
    };

    CaseOutcome {
        exit_code,
        peer_received,
        stderr: String::from_utf8_lossy(&std::fs::read(&stderr_path).unwrap_or_default())
            .into_owned(),
        recorded_stdout,
    }
}

fn wait_for_socket(socket: &Path) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while std::os::unix::net::UnixStream::connect(socket).is_err() {
        assert!(Instant::now() < deadline, "the recorder never listened");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

fn assert_socket_untouched(mode: &str) {
    let outcome = run_case(mode);
    assert_eq!(
        outcome.exit_code,
        Some(0),
        "{mode}: the helper failed (91: the shim never connected, 93: setup)\n    stderr: {}",
        outcome.stderr.trim()
    );
    let expected = payload();
    assert!(
        outcome.peer_received == expected,
        "{mode}: the program's socket carried bytes it never wrote: expected the {} payload \
         bytes, got {} bytes\n    received: {:02x?}\n    stderr: {}",
        expected.len(),
        outcome.peer_received.len(),
        outcome.peer_received,
        outcome.stderr.trim()
    );
    // Failing open does not mean going dark: the stdout written after the
    // recorder fd was lost still reaches the recorder, on a new connection.
    assert!(
        contains(&outcome.recorded_stdout, STDOUT_MARKER),
        "{mode}: the stdout written after the recorder fd was closed never reached the \
         recorder; recorded stdout: {:?}",
        String::from_utf8_lossy(&outcome.recorded_stdout)
    );
}

/// `close_range(3, ~0)` — what ssh's `closefrom(STDERR_FILENO + 1)` does —
/// then a socket at the recorder's old number: the socket carries only the
/// program's bytes.
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn close_range_then_reused_fd_carries_only_the_programs_bytes() {
    assert_socket_untouched("close_range");
}

/// The same through glibc's `close_range` wrapper, which the shim hooks.
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn libc_close_range_then_reused_fd_carries_only_the_programs_bytes() {
    assert_socket_untouched("close_range_libc");
}

/// The same through glibc's `closefrom`.
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn closefrom_then_reused_fd_carries_only_the_programs_bytes() {
    assert_socket_untouched("closefrom");
}

/// The same through a plain `close` of the recorder fd.
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn close_then_reused_fd_carries_only_the_programs_bytes() {
    assert_socket_untouched("close");
}

/// The program `dup2`s its own socket over the live recorder fd.
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn dup2_over_the_recorder_fd_carries_only_the_programs_bytes() {
    assert_socket_untouched("dup2");
}
