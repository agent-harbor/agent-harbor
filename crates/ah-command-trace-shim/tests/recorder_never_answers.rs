// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A recorder that hangs costs the traced program one bounded wait, not its
//! progress.
//!
//! Spec: `specs/Command-Execution-Tracing.md` § "2. Fail-Open Connection
//! Strategy".
//!
//! Each case runs **this test binary** as the program under the real shim,
//! like `recorder_ends_first.rs`, against a socket whose owner stays alive and
//! does nothing at one point: it never takes the connection, its queue is
//! full, or it takes the handshake and then reads nothing. How often the
//! program connected shows whether it waited once or at every event, without
//! a wall-clock threshold.
//!
//! The shim connects while it is loaded, before the helper runs. A case about
//! something the helper does first (a timer, a second thread) therefore serves
//! that connection, and the helper closes it when it is ready for the next.

#![cfg(unix)]

use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use ah_command_trace_proto::{HandshakeResponse, Response, encode_ssz};

/// Selects the helper, and what it does.
const HELPER_ENV: &str = "AH_TEST_RECORDER_HANGS_HELPER";
/// Keeps an outer session's shim out of the helper; see
/// `trace_connection_send_buffer.rs`.
const LEAVE_MARKER: &str = "AH_CMDTRACE_DISABLE_AUTO_PROPAGATION";
/// Hang detector, below nextest's own limit of 60 s. The shim's wait is 10 s.
const STEP_LIMIT: Duration = Duration::from_secs(50);

/// How many bytes `flood` writes: more than the connection's send buffer
/// holds, which Linux makes twice the 1 MiB the shim asks for.
const FLOOD_BYTES: usize = 6 * 1024 * 1024;

const EXIT_DONE: i32 = 7;
const EXIT_SETUP_FAILED: i32 = 93;
const EXIT_BAD_ENV: i32 = 94;

#[ctor::ctor]
fn recorder_hangs_helper() {
    let Some(action) = std::env::var_os(HELPER_ENV) else {
        return;
    };
    let code = helper(&action.to_string_lossy());
    // SAFETY: ends the helper through the hooked `exit`, as a C program's
    // `main` returning would.
    unsafe { libc::exit(code) };
}

/// Close every descriptor but the standard ones, as a daemon does: the shim's
/// next event connects again.
fn close_the_recorder_connection() {
    for fd in 3..2048 {
        // SAFETY: before libtest's `main` this process uses none of them.
        unsafe { libc::close(fd) };
    }
}

fn set_errno(code: libc::c_int) {
    // SAFETY: this thread's errno slot.
    unsafe {
        #[cfg(target_os = "linux")]
        {
            *libc::__errno_location() = code;
        }
        #[cfg(target_os = "macos")]
        {
            *libc::__error() = code;
        }
    }
}

extern "C" fn on_alarm(_: libc::c_int) {}

/// Runs in the traced process before libtest's `main`.
fn helper(action: &str) -> i32 {
    // SAFETY: plain libc calls on this process's own descriptors, children,
    // timer and signal dispositions, before it has a second thread.
    unsafe {
        match action {
            // Several events, among them the end of a child.
            "events" => {
                for _ in 0..3 {
                    if libc::write(1, c"w".as_ptr().cast(), 1) != 1 {
                        return EXIT_SETUP_FAILED;
                    }
                }
                let child = libc::fork();
                if child == 0 {
                    libc::_exit(0);
                }
                let mut status = 0;
                if child < 0 || libc::waitpid(child, &raw mut status, 0) != child {
                    return EXIT_SETUP_FAILED;
                }
            }
            "flood" => {
                let block = [b'f'; 64 * 1024];
                for _ in 0..FLOOD_BYTES / block.len() {
                    let mut written = 0;
                    while written < block.len() {
                        let n =
                            libc::write(1, block[written..].as_ptr().cast(), block.len() - written);
                        let Ok(n) = usize::try_from(n) else {
                            return EXIT_SETUP_FAILED;
                        };
                        written += n;
                    }
                }
            }
            // Signals keep arriving while the shim waits for its handshake.
            "signals" => {
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = on_alarm as extern "C" fn(libc::c_int) as usize;
                action.sa_flags = libc::SA_RESTART;
                let every = libc::itimerval {
                    it_interval: libc::timeval {
                        tv_sec: 0,
                        tv_usec: 20_000,
                    },
                    it_value: libc::timeval {
                        tv_sec: 0,
                        tv_usec: 20_000,
                    },
                };
                if libc::sigaction(libc::SIGALRM, &raw const action, std::ptr::null_mut()) != 0
                    || libc::setitimer(libc::ITIMER_REAL, &raw const every, std::ptr::null_mut())
                        != 0
                {
                    return EXIT_SETUP_FAILED;
                }
                close_the_recorder_connection();
                if libc::write(1, c"s".as_ptr().cast(), 1) != 1 {
                    return EXIT_SETUP_FAILED;
                }
            }
            // A report that fails does not show in `errno`.
            "errno" => {
                close_the_recorder_connection();
                set_errno(libc::ENOTTY);
                if libc::write(1, c"e".as_ptr().cast(), 1) != 1
                    || std::io::Error::last_os_error().raw_os_error() != Some(libc::ENOTTY)
                {
                    return EXIT_SETUP_FAILED;
                }
            }
            // Forks of a process with a second thread: the shim opens each
            // child's connection before the fork.
            "threaded-forks" => {
                std::thread::spawn(|| std::thread::sleep(STEP_LIMIT));
                for _ in 0..5 {
                    let child = libc::fork();
                    if child == 0 {
                        libc::_exit(0);
                    }
                    let mut status = 0;
                    if child < 0 || libc::waitpid(child, &raw mut status, 0) != child {
                        return EXIT_SETUP_FAILED;
                    }
                }
            }
            _ => return EXIT_BAD_ENV,
        }
    }
    EXIT_DONE
}

fn shim() -> std::path::PathBuf {
    let shim = ah_safety_harness::locate_command_trace_shim().expect("the built shim");
    assert!(Path::new(&shim).is_file(), "{}", shim.display());
    shim
}

fn spawn(action: &str, home: &Path, socket: &Path) -> Child {
    Command::new(std::env::current_exe().expect("this test binary"))
        .env_clear()
        .env(HELPER_ENV, action)
        .env("AH_CMDTRACE_SOCKET", socket)
        .env("AH_CMDTRACE_LOG", "0")
        .env(ah_safety_harness::preload_variable(), shim().as_os_str())
        .env(LEAVE_MARKER, "1")
        .env("HOME", home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn the helper under the shim")
}

/// Wait for the helper's end and return how many bytes it printed.
fn finish(action: &str, mut child: Child) -> usize {
    let mut stdout = child.stdout.take().expect("the helper's stdout");
    let printed = std::thread::spawn(move || {
        let mut all = Vec::new();
        stdout.read_to_end(&mut all).map(|_| all.len())
    });
    let deadline = Instant::now() + STEP_LIMIT;
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait for the helper") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{action}: the program still waited for its recorder after {STEP_LIMIT:?}");
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(status.code(), Some(EXIT_DONE), "{action}: {status}");
    printed.join().expect("the reader").expect("the helper's stdout")
}

fn socket_dir() -> tempfile::TempDir {
    tempfile::Builder::new().prefix("ahrechang").tempdir().expect("temp dir")
}

/// Take the connections waiting on `listener`, without blocking.
fn waiting_connections(listener: &UnixListener) -> Vec<UnixStream> {
    listener.set_nonblocking(true).expect("nonblocking listener");
    std::iter::from_fn(|| listener.accept().ok().map(|(stream, _)| stream)).collect()
}

/// Read one frame and return its size.
fn read_frame(stream: &mut UnixStream) -> std::io::Result<usize> {
    let mut len = [0u8; 4];
    stream.read_exact(&mut len)?;
    let mut body = vec![0u8; u32::from_le_bytes(len) as usize];
    stream.read_exact(&mut body)?;
    Ok(body.len())
}

/// Take the shim's next connection.
fn accept(listener: &UnixListener) -> UnixStream {
    listener.set_nonblocking(true).expect("nonblocking listener");
    let deadline = Instant::now() + STEP_LIMIT;
    let stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(error) => panic!("accept: {error}"),
        }
        assert!(Instant::now() < deadline, "the shim did not connect");
        std::thread::sleep(Duration::from_millis(5));
    };
    stream.set_nonblocking(false).expect("blocking stream");
    stream.set_read_timeout(Some(STEP_LIMIT)).expect("read timeout");
    stream
}

/// Serve the shim's next connection until the program closes it.
fn serve(listener: &UnixListener) -> std::thread::JoinHandle<()> {
    let mut stream = accept(listener);
    read_frame(&mut stream).expect("the handshake");
    answer_handshake(&mut stream).expect("the answer");
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut stream, &mut std::io::sink());
    })
}

fn answer_handshake(stream: &mut UnixStream) -> std::io::Result<()> {
    let ack = encode_ssz(&Response::Handshake(HandshakeResponse {
        success: true,
        error_message: None,
    }));
    stream.write_all(&(ack.len() as u32).to_le_bytes())?;
    stream.write_all(&ack)
}

/// The listener's queue takes the connection and nobody serves it. The program
/// waits once: three more events and a child's end open no second connection.
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn a_recorder_that_never_accepts_is_waited_for_once() {
    let dir = socket_dir();
    let socket = dir.path().join("r.sock");
    let listener = UnixListener::bind(&socket).expect("bind the recorder socket");
    assert_eq!(finish("events", spawn("events", dir.path(), &socket)), 3);
    assert_eq!(
        waiting_connections(&listener).len(),
        1,
        "the program connected again to a recorder that had not answered"
    );
}

/// On Linux a `connect` waits while the listener's queue is full.
///
/// @spec specs/Command-Execution-Tracing.md
#[cfg(target_os = "linux")]
#[test]
fn a_recorder_with_a_full_queue_does_not_hold_the_program() {
    use std::os::fd::AsRawFd as _;

    let dir = socket_dir();
    let socket = dir.path().join("r.sock");
    let listener = UnixListener::bind(&socket).expect("bind the recorder socket");
    // SAFETY: shortens the queue of a listening socket this test owns.
    assert_eq!(unsafe { libc::listen(listener.as_raw_fd(), 0) }, 0);
    // A queue of 0 takes one connection.
    let _first = UnixStream::connect(&socket).expect("fill the queue");
    assert_eq!(finish("events", spawn("events", dir.path(), &socket)), 3);
    assert_eq!(
        waiting_connections(&listener).len(),
        1,
        "the queue was not full"
    );
}

/// The recorder answers the handshake and then reads nothing. The program's
/// own output arrives whole, and once the buffer has been full for the shim's
/// patience no further connection is opened.
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn a_recorder_that_stops_reading_does_not_hold_the_program() {
    let dir = socket_dir();
    let socket = dir.path().join("r.sock");
    let listener = UnixListener::bind(&socket).expect("bind the recorder socket");
    let child = spawn("flood", dir.path(), &socket);
    let mut stream = accept(&listener);
    read_frame(&mut stream).expect("the handshake");
    answer_handshake(&mut stream).expect("the answer");
    assert_eq!(finish("flood", child), FLOOD_BYTES);
    assert_eq!(
        waiting_connections(&listener).len(),
        0,
        "the program connected again to a recorder that had stopped reading"
    );
}

/// The answer takes a second while a timer interrupts the wait 50 times: the
/// connection is made all the same, and the program's output arrives on it.
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn signals_do_not_cost_a_program_its_connection() {
    let dir = socket_dir();
    let socket = dir.path().join("r.sock");
    let listener = UnixListener::bind(&socket).expect("bind the recorder socket");
    let child = spawn("signals", dir.path(), &socket);
    let first = serve(&listener);
    let mut stream = accept(&listener);
    read_frame(&mut stream).expect("the handshake");
    std::thread::sleep(Duration::from_secs(1));
    answer_handshake(&mut stream).expect("the answer");
    assert!(
        read_frame(&mut stream).expect("the program's output") > 0,
        "an empty report"
    );
    let drained =
        std::thread::spawn(move || std::io::copy(&mut stream, &mut std::io::sink()).is_ok());
    assert_eq!(finish("signals", child), 1);
    assert!(drained.join().expect("the reader"), "the connection broke");
    first.join().expect("the first connection");
}

/// Runs `action`, whose first connection is served and whose later ones are
/// not. Returns how many bytes it printed and how many connections waited.
fn served_once(action: &str) -> (usize, usize) {
    let dir = socket_dir();
    let socket = dir.path().join("r.sock");
    let listener = UnixListener::bind(&socket).expect("bind the recorder socket");
    let child = spawn(action, dir.path(), &socket);
    let first = serve(&listener);
    let printed = finish(action, child);
    first.join().expect("the first connection");
    (printed, waiting_connections(&listener).len())
}

/// Each signal starts the kernel's own timeout anew, so a timer that never
/// stops must not make the wait endless.
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn signals_do_not_prolong_the_wait_for_ever() {
    assert_eq!(served_once("signals"), (1, 1));
}

/// @spec specs/Command-Execution-Tracing.md
#[test]
fn a_report_that_fails_does_not_change_errno() {
    assert_eq!(served_once("errno"), (1, 1));
}

/// A program with several threads waits for one child's connection, not for
/// every child's.
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn forks_do_not_each_wait_for_a_hung_recorder() {
    assert_eq!(served_once("threaded-forks"), (0, 1));
}
