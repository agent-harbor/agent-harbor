// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A recorder that ends before the traced program does not end the program.
//!
//! Spec: `specs/Command-Execution-Tracing.md` § "2. Fail-Open Connection
//! Strategy".
//!
//! A write to a socket whose reader is gone raises `SIGPIPE`, whose default
//! action ends the process. The shim writes its frames from inside the traced
//! program, so it must send them without that signal, and must not change what
//! the signal means to the program itself.
//!
//! Each case runs **this test binary** as the program under the real shim,
//! like `trace_connection_send_buffer.rs`. The helper reports once, so its
//! recorder connection is open, and says so on stdout. The recorder then goes
//! away, the test closes the helper's stdin, and the helper does one more
//! thing the shim reports.

#![cfg(unix)]

use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use ah_command_trace_proto::{HandshakeResponse, Response, encode_ssz};

/// Selects the helper, and what it does after the recorder ended.
const HELPER_ENV: &str = "AH_TEST_RECORDER_ENDS_HELPER";
/// Keeps an outer session's shim out of the helper; see
/// `trace_connection_send_buffer.rs`.
const LEAVE_MARKER: &str = "AH_CMDTRACE_DISABLE_AUTO_PROPAGATION";
/// Hang detector for one step of a case.
const STEP_LIMIT: Duration = Duration::from_secs(60);

/// The helper ran to its end.
const EXIT_DONE: i32 = 7;
const EXIT_SETUP_FAILED: i32 = 93;
const EXIT_BAD_ENV: i32 = 94;

#[ctor::ctor]
fn recorder_ends_helper() {
    let Some(action) = std::env::var_os(HELPER_ENV) else {
        return;
    };
    let code = helper(&action.to_string_lossy());
    // SAFETY: ends the helper through the hooked `exit`, as a C program's
    // `main` returning would.
    unsafe { libc::exit(code) };
}

/// Runs in the traced process before libtest's `main`.
fn helper(action: &str) -> i32 {
    // SAFETY: plain libc calls on this process's own descriptors, children
    // and signal dispositions, before it has a second thread.
    unsafe {
        // What a C program starts with; Rust's runtime would ignore it.
        if libc::signal(libc::SIGPIPE, libc::SIG_DFL) == libc::SIG_ERR {
            return EXIT_SETUP_FAILED;
        }
        // Opens the connection: the shim connects on the first event.
        if libc::write(1, c"r".as_ptr().cast(), 1) != 1 {
            return EXIT_SETUP_FAILED;
        }
        let mut byte = 0u8;
        if libc::read(0, (&raw mut byte).cast(), 1) != 0 {
            return EXIT_SETUP_FAILED;
        }
        match action {
            // `CommandEnd` for the child, from the wait hook.
            "wait" => {
                let child = libc::fork();
                if child == 0 {
                    libc::_exit(0);
                }
                let mut status = 0;
                if child < 0
                    || libc::waitpid(child, &raw mut status, 0) != child
                    || !libc::WIFEXITED(status)
                    || libc::WEXITSTATUS(status) != 0
                {
                    return EXIT_SETUP_FAILED;
                }
            }
            // `CommandChunk`, from the write hook, through the client.
            // Twice: the second one meets the connection the first one lost.
            "write" => {
                for _ in 0..2 {
                    if libc::write(1, c"w".as_ptr().cast(), 1) != 1 {
                        return EXIT_SETUP_FAILED;
                    }
                }
            }
            // `CommandEnd` for the process itself, from the exit hook alone.
            "exit" => {}
            // The program's own broken pipe, after the shim met one.
            "own-pipe" => {
                let mut pipe = [0; 2];
                if libc::write(1, c"w".as_ptr().cast(), 1) != 1
                    || libc::pipe(pipe.as_mut_ptr()) != 0
                    || libc::close(pipe[0]) != 0
                {
                    return EXIT_SETUP_FAILED;
                }
                libc::write(pipe[1], c"p".as_ptr().cast(), 1);
            }
            _ => return EXIT_BAD_ENV,
        }
    }
    EXIT_DONE
}

/// Take one connection on `listener`, answer its handshake, and wait for the
/// first bytes of its reports.
fn accept_and_read_one_report(listener: &UnixListener) -> std::io::Result<UnixStream> {
    let (mut stream, _) = listener.accept()?;
    stream.set_read_timeout(Some(STEP_LIMIT))?;
    let mut len = [0u8; 4];
    stream.read_exact(&mut len)?;
    let mut body = vec![0u8; u32::from_le_bytes(len) as usize];
    stream.read_exact(&mut body)?;
    let ack = encode_ssz(&Response::Handshake(HandshakeResponse {
        success: true,
        error_message: None,
    }));
    stream.write_all(&(ack.len() as u32).to_le_bytes())?;
    stream.write_all(&ack)?;
    stream.read_exact(&mut len)?;
    Ok(stream)
}

/// Run the helper with `action`. With `recorder_ends`, its recorder is gone
/// before the action; otherwise it stays until the helper has ended. Without
/// `stderr_is_read`, the helper's stderr is a pipe whose reader is gone too.
/// Returns how the helper ended and what arrived on its stderr.
fn run(action: &str, recorder_ends: bool, stderr_is_read: bool) -> (ExitStatus, String) {
    let dir = tempfile::Builder::new().prefix("ahrecend").tempdir().expect("temp dir");
    let socket = dir.path().join("r.sock");
    let listener = UnixListener::bind(&socket).expect("bind the recorder socket");
    let (connected, connection) = mpsc::channel();
    std::thread::spawn(move || {
        let stream = accept_and_read_one_report(&listener);
        // The listener goes too: nobody takes a second connection.
        drop(listener);
        let _ = connected.send(stream);
    });

    let mut child = Command::new(std::env::current_exe().expect("this test binary"))
        .env_clear()
        .env(HELPER_ENV, action)
        .env("AH_CMDTRACE_SOCKET", &socket)
        .env("AH_CMDTRACE_LOG", "0")
        .env(ah_safety_harness::preload_variable(), shim().as_os_str())
        .env(LEAVE_MARKER, "1")
        .env("HOME", dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn the helper under the shim");
    let mut ready = [0u8; 1];
    let mut stdout = child.stdout.take().expect("the helper's stdout");
    stdout.read_exact(&mut ready).expect("the helper's first byte");
    let stream = connection
        .recv_timeout(STEP_LIMIT)
        .expect("the shim reported to the recorder")
        .expect("the recorder's exchange with the shim");

    let mut kept = Some(stream);
    let mut drained = None;
    if recorder_ends {
        // Closes the only copy: the helper's next report has no reader.
        drop(kept.take());
    } else if let Some(mut stream) = kept.take() {
        drained = Some(std::thread::spawn(move || {
            std::io::copy(&mut stream, &mut std::io::sink())
        }));
    }
    let stderr = child.stderr.take().filter(|_| stderr_is_read);
    drop(child.stdin.take());

    let deadline = Instant::now() + STEP_LIMIT;
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait for the helper") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{action}: the helper did not end within {STEP_LIMIT:?}");
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    if let Some(drained) = drained {
        let _ = drained.join();
    }
    let mut said = String::new();
    if let Some(mut stderr) = stderr {
        stderr.read_to_string(&mut said).expect("the helper's stderr");
    }
    (status, said)
}

fn shim() -> std::path::PathBuf {
    let shim = ah_safety_harness::locate_command_trace_shim().expect("the built shim");
    assert!(Path::new(&shim).is_file(), "{}", shim.display());
    shim
}

/// Whatever the shim reports next, the program runs to its own end, and the
/// shim says nothing on the program's stderr.
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn a_program_outlives_its_recorder() {
    for action in ["wait", "write", "exit"] {
        for recorder_ends in [false, true] {
            for stderr_is_read in [true, false] {
                let (status, said) = run(action, recorder_ends, stderr_is_read);
                let case = format!(
                    "{action}, the recorder ended first: {recorder_ends}, stderr is read: {stderr_is_read}"
                );
                assert_eq!(status.code(), Some(EXIT_DONE), "{case}: {status}; {said}");
                assert_eq!(said, "", "{case}: the shim wrote to the program's stderr");
            }
        }
    }
}

/// The program's own `SIGPIPE` keeps its default action.
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn a_programs_own_broken_pipe_still_ends_it() {
    for recorder_ends in [false, true] {
        let (status, said) = run("own-pipe", recorder_ends, true);
        assert_eq!(
            status.signal(),
            Some(libc::SIGPIPE),
            "the recorder ended first: {recorder_ends}: {status}; {said}"
        );
    }
}
