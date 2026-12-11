// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! How the command supervisor tells its parent's stop requests from stray
//! signals ([`next_request`]), with real signals, a real FIFO and real child
//! processes; nothing is mocked.
//!
//! The supervisor's side runs in a **forked** child of the test: its signals
//! must be blocked in every thread of its process (a process-directed signal
//! goes to any thread that does not block it), and only a forked child of the
//! multithreaded test harness has a single thread. The test process is that
//! child's parent, as the recorder is the supervisor's. The child reports
//! through a socket pair and its exit status; it never returns into the
//! harness (it ends with `_exit`).

use super::*;
use crate::test_log::{ensure, logged};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Instant;

/// How long a forked child may take before the test kills it.
const CHILD_LIMIT: Duration = Duration::from_secs(20);

/// Fork a single-threaded child that runs `body` and exits with its result
/// (`0` for `Ok`; `1` after writing the error to `report`). A panic exits 2.
fn fork_child(
    report: UnixStream,
    body: impl FnOnce(&mut UnixStream) -> Result<(), String>,
) -> Result<libc::pid_t, String> {
    // SAFETY: fork(2); the child only runs `body` and `_exit`s.
    match unsafe { libc::fork() } {
        -1 => Err(format!("fork: {}", io::Error::last_os_error())),
        0 => {
            let mut report = report;
            let code = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                body(&mut report)
            })) {
                Ok(Ok(())) => 0,
                Ok(Err(message)) => {
                    let _ = writeln!(report, "error: {message}");
                    1
                }
                Err(_) => 2,
            };
            drop(report);
            // SAFETY: ends the forked child without running the harness's
            // exit handlers.
            unsafe { libc::_exit(code) }
        }
        child => Ok(child),
    }
}

/// Wait for `child` (a child this test forked) to exit, killing it at
/// [`CHILD_LIMIT`]; its exit code, or `None` if it had to be killed or did
/// not exit normally.
fn wait_child(child: libc::pid_t) -> Option<i32> {
    let deadline = Instant::now() + CHILD_LIMIT;
    loop {
        let mut status = 0;
        // SAFETY: waits for our own child.
        let reaped = unsafe { libc::waitpid(child, &mut status, libc::WNOHANG) };
        if reaped == child {
            return libc::WIFEXITED(status).then(|| libc::WEXITSTATUS(status));
        }
        if reaped == -1 {
            return None;
        }
        if Instant::now() >= deadline {
            // SAFETY: the pid of the child this test forked, not yet reaped.
            unsafe {
                libc::kill(child, libc::SIGKILL);
                libc::waitpid(child, &mut status, 0);
            }
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Send `signal` to `target` from a process other than the caller (a forked
/// child that signals and exits), so its `si_pid` is not the caller's.
fn signal_from_another_process(target: libc::pid_t, signal: libc::c_int) -> Result<(), String> {
    // SAFETY: fork(2); the child only calls kill(2) and _exit(2).
    let sender = unsafe { libc::fork() };
    if sender == -1 {
        return Err(format!("fork: {}", io::Error::last_os_error()));
    }
    if sender == 0 {
        // SAFETY: as above.
        unsafe {
            libc::_exit(if libc::kill(target, signal) == 0 {
                0
            } else {
                1
            })
        }
    }
    let mut status = 0;
    // SAFETY: waits for the sender this function forked.
    unsafe { libc::waitpid(sender, &mut status, 0) };
    if libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0 {
        Ok(())
    } else {
        Err(format!("the sender could not signal {target}: {status}"))
    }
}

/// One byte each way: the forked side and the test take turns.
fn step(stream: &mut UnixStream, byte: u8) -> Result<(), String> {
    stream.write_all(&[byte]).map_err(|e| format!("write step: {e}"))
}

fn await_step(stream: &mut UnixStream) -> Result<u8, String> {
    let mut byte = [0u8];
    stream.read_exact(&mut byte).map_err(|e| format!("read step: {e}"))?;
    Ok(byte[0])
}

fn rest(stream: &mut UnixStream) -> String {
    let mut text = String::new();
    let _ = stream.read_to_string(&mut text);
    text
}

/// The choice among requests: `SIGUSR1` (hurry) wins, otherwise the first;
/// anything else is not a request.
#[test]
fn the_strongest_request_is_kept() {
    logged("the_strongest_request_is_kept", |log| {
        let cases = [
            (0, 0, 0),
            (0, libc::SIGTERM, libc::SIGTERM),
            (libc::SIGTERM, libc::SIGHUP, libc::SIGTERM),
            (libc::SIGHUP, libc::SIGTERM, libc::SIGHUP),
            (libc::SIGTERM, libc::SIGUSR1, libc::SIGUSR1),
            (libc::SIGUSR1, libc::SIGTERM, libc::SIGUSR1),
            (0, libc::SIGINT, 0),
            (libc::SIGTERM, libc::SIGKILL, libc::SIGTERM),
        ];
        for (chosen, next, expected) in cases {
            ensure!(
                log,
                strongest(chosen, next) == expected,
                "strongest({chosen}, {next}) = {expected}"
            );
        }
        let channel = StopChannel::new().map_err(|e| e.to_string())?;
        ensure!(
            log,
            channel.request(libc::SIGINT).is_err(),
            "SIGINT is not a request the channel carries"
        );
        Ok(())
    });
}

/// The supervisor removes the channel's FIFO and private directory once it
/// has opened its end, and requests still flow through the open descriptors;
/// a FIFO it was not handed in a [`StopChannel`]'s directory is opened but
/// left in place.
#[test]
fn the_supervisor_removes_the_channel_once_open() {
    logged("the_supervisor_removes_the_channel_once_open", |log| {
        let channel = StopChannel::new().map_err(|e| format!("stop channel: {e}"))?;
        let fifo = channel.env().1.to_path_buf();
        let directory = fifo.parent().ok_or("the FIFO has a directory")?.to_path_buf();
        let requests = StopRequests::open(&fifo).map_err(|e| format!("open: {e}"))?;
        ensure!(
            log,
            !fifo.exists(),
            "the FIFO is removed: {}",
            fifo.display()
        );
        ensure!(
            log,
            !directory.exists(),
            "the private directory is removed: {}",
            directory.display()
        );
        channel.request(libc::SIGTERM).map_err(|e| format!("request: {e}"))?;
        let got = requests.take().map_err(|e| format!("take: {e}"))?;
        ensure!(log, got == libc::SIGTERM, "the request still flows: {got}");
        // Dropping the channel after the supervisor removed its directory is
        // quiet.
        drop(channel);

        let scratch = tempfile::tempdir().map_err(|e| e.to_string())?;
        let foreign = scratch.path().join("stop");
        let c_path = std::ffi::CString::new(foreign.as_os_str().as_encoded_bytes())
            .map_err(|e| e.to_string())?;
        // SAFETY: a valid NUL-terminated path.
        if unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) } != 0 {
            return Err(format!("mkfifo: {}", io::Error::last_os_error()));
        }
        let _requests = StopRequests::open(&foreign).map_err(|e| format!("open: {e}"))?;
        ensure!(
            log,
            foreign.exists(),
            "a FIFO outside a channel directory stays: {}",
            foreign.display()
        );
        Ok(())
    });
}

/// The defect recorded on 2026-11-19 (a recorder's stop dropped on macOS),
/// reproduced as it was measured: the parent's `SIGTERM` arrives while the supervisor's
/// signals are blocked, another child of the supervisor exits before they
/// are unblocked, and only then does the supervisor wait. Darwin then
/// reports the `SIGTERM` as sent by that child, and the sender rule drops it.
/// With the stop channel the request is honoured on both platforms.
///
/// The same sequence without a channel is logged as well: Linux keeps the
/// pending signal's own sender, so the sender rule must still honour it
/// there (asserted); on Darwin it is logged only, being the kernel's
/// behaviour rather than ours.
#[test]
#[serial_test::serial(process_state)]
fn a_requested_stop_survives_a_pending_signal_read_with_another_sender() {
    logged(
        "a_requested_stop_survives_a_pending_signal_read_with_another_sender",
        |log| {
            for channel in [true, false] {
                let got = pending_stop_after_a_child_exit(log, channel)?;
                log.line(format!("channel={channel}: request read as {got}"));
                if channel || cfg!(target_os = "linux") {
                    ensure!(
                        log,
                        got == libc::SIGTERM,
                        "the parent's stop is honoured (channel {channel}): got {got}"
                    );
                }
            }
            Ok(())
        },
    );
}

/// Run the measured sequence in a forked supervisor side; the request it
/// read.
fn pending_stop_after_a_child_exit(
    log: &crate::test_log::UnitLog,
    with_channel: bool,
) -> Result<libc::c_int, String> {
    let channel = if with_channel {
        Some(StopChannel::new().map_err(|e| format!("stop channel: {e}"))?)
    } else {
        None
    };
    let fifo = channel.as_ref().map(|channel| channel.env().1.to_path_buf());
    let (mut ours, theirs) = UnixStream::pair().map_err(|e| e.to_string())?;
    let supervisor = fork_child(theirs, move |report| {
        let signals = DeferredSignals::new().map_err(|e| format!("defer: {e}"))?;
        let requests = match &fifo {
            Some(path) => Some(StopRequests(open_fifo(path).map_err(|e| e.to_string())?)),
            None => None,
        };
        step(report, b'r')?;
        // The parent has sent its stop: it waits, blocked.
        await_step(report)?;
        // SAFETY: fork(2); the child only exits.
        let other = unsafe { libc::fork() };
        if other == 0 {
            // SAFETY: as above.
            unsafe { libc::_exit(0) }
        }
        if other == -1 {
            return Err(format!("fork: {}", io::Error::last_os_error()));
        }
        // It has exited (SIGCHLD posted), and is not reaped yet.
        // SAFETY: plain data, filled by the kernel.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: waits without reaping for our own child.
        if unsafe {
            libc::waitid(
                libc::P_PID,
                other as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOWAIT,
            )
        } != 0
        {
            return Err(format!("waitid: {}", io::Error::last_os_error()));
        }
        let parent = unsafe { libc::getppid() };
        let got = next_request(
            &signals,
            Duration::from_secs(5),
            parent,
            requests.as_ref(),
            &mut Hangup::watch(),
        )
        .map_err(|e| format!("wait: {e}"))?;
        // SAFETY: reaps our own child.
        unsafe { libc::waitpid(other, std::ptr::null_mut(), 0) };
        write!(report, "{got}").map_err(|e| e.to_string())?;
        // Dropping the deferral would act on what is still pending.
        std::mem::forget(signals);
        Ok(())
    })?;
    let outcome = (|| {
        if await_step(&mut ours)? != b'r' {
            return Err("the supervisor side did not get ready".to_owned());
        }
        if let Some(channel) = &channel {
            channel.request(libc::SIGTERM).map_err(|e| format!("request: {e}"))?;
        }
        // SAFETY: signals the child this test forked.
        if unsafe { libc::kill(supervisor, libc::SIGTERM) } != 0 {
            return Err(format!("kill: {}", io::Error::last_os_error()));
        }
        step(&mut ours, b's')
    })();
    let status = wait_child(supervisor);
    let report = rest(&mut ours);
    log.line(format!(
        "channel={with_channel}: supervisor side exited {status:?}, reported {report:?}"
    ));
    outcome?;
    if status != Some(0) {
        return Err(format!("supervisor side failed: {status:?}: {report}"));
    }
    report.trim().parse().map_err(|e| format!("report {report:?}: {e}"))
}

/// With a channel, a signal is only a doorbell: a `SIGTERM`, `SIGHUP` or
/// `SIGUSR1` with no request behind it — from the parent itself, or from a
/// process of the tree (a tool's `kill 0`) — ends the wait and stops
/// nothing. A request then rung by another process's signal (the sender
/// Darwin may report) is honoured.
#[test]
#[serial_test::serial(process_state)]
fn with_a_channel_only_a_request_stops_the_supervisor() {
    logged(
        "with_a_channel_only_a_request_stops_the_supervisor",
        |log| {
            let channel = StopChannel::new().map_err(|e| format!("stop channel: {e}"))?;
            let fifo = channel.env().1.to_path_buf();
            let rounds: [(libc::c_int, bool, bool, libc::c_int); 6] = [
                // (signal, from the parent, with a request, expected)
                (libc::SIGTERM, true, false, 0),
                (libc::SIGHUP, true, false, 0),
                (libc::SIGUSR1, true, false, 0),
                (libc::SIGTERM, false, false, 0),
                (libc::SIGHUP, false, false, 0),
                (libc::SIGTERM, false, true, libc::SIGTERM),
            ];
            let observed = run_rounds(log, Some(&channel), Some(fifo), &rounds)?;
            ensure!(
                log,
                observed == rounds.map(|round| round.3),
                "each round read as expected: {observed:?}"
            );
            Ok(())
        },
    );
}

/// Without a channel the sender decides: a signal from another process is
/// dropped, the parent's is a request (sent while the supervisor waits, so
/// nothing else is posted in between).
#[test]
#[serial_test::serial(process_state)]
fn without_a_channel_only_the_parents_signal_stops_the_supervisor() {
    logged(
        "without_a_channel_only_the_parents_signal_stops_the_supervisor",
        |log| {
            let rounds: [(libc::c_int, bool, bool, libc::c_int); 3] = [
                (libc::SIGTERM, false, false, 0),
                (libc::SIGUSR1, false, false, 0),
                (libc::SIGTERM, true, false, libc::SIGTERM),
            ];
            let observed = run_rounds(log, None, None, &rounds)?;
            ensure!(
                log,
                observed == rounds.map(|round| round.3),
                "each round read as expected: {observed:?}"
            );
            Ok(())
        },
    );
}

/// For each round, the parent (this test) optionally writes a request and
/// sends the signal, from itself or another process; the forked supervisor
/// side waits once per round. Returns what each wait read. A wait must end
/// before its timeout, so a round whose signal never arrived does not pass
/// as "nothing requested".
fn run_rounds<const N: usize>(
    log: &crate::test_log::UnitLog,
    channel: Option<&StopChannel>,
    fifo: Option<PathBuf>,
    rounds: &[(libc::c_int, bool, bool, libc::c_int); N],
) -> Result<[libc::c_int; N], String> {
    const WAIT: Duration = Duration::from_secs(10);
    let (mut ours, theirs) = UnixStream::pair().map_err(|e| e.to_string())?;
    let supervisor = fork_child(theirs, move |report| {
        let signals = DeferredSignals::new().map_err(|e| format!("defer: {e}"))?;
        let requests = match &fifo {
            Some(path) => Some(StopRequests(open_fifo(path).map_err(|e| e.to_string())?)),
            None => None,
        };
        let parent = unsafe { libc::getppid() };
        for _ in 0..N {
            step(report, b'r')?;
            let started = Instant::now();
            let got = next_request(
                &signals,
                WAIT,
                parent,
                requests.as_ref(),
                &mut Hangup::watch(),
            )
            .map_err(|e| format!("wait: {e}"))?;
            if started.elapsed() >= WAIT / 2 {
                return Err("the wait was not ended by the round's signal".to_owned());
            }
            write!(report, "{got} ").map_err(|e| e.to_string())?;
        }
        std::mem::forget(signals);
        Ok(())
    })?;
    let mut observed = [0; N];
    let outcome = (|| {
        for (&(signal, from_parent, with_request, _), slot) in rounds.iter().zip(&mut observed) {
            if await_step(&mut ours)? != b'r' {
                return Err("the supervisor side did not get ready".to_owned());
            }
            if with_request {
                channel
                    .ok_or("a request needs a channel")?
                    .request(signal)
                    .map_err(|e| format!("request: {e}"))?;
            }
            if from_parent {
                // SAFETY: signals the child this test forked.
                if unsafe { libc::kill(supervisor, signal) } != 0 {
                    return Err(format!("kill: {}", io::Error::last_os_error()));
                }
            } else {
                signal_from_another_process(supervisor, signal)?;
            }
            // The supervisor side's answer to this round.
            let mut answer = Vec::new();
            loop {
                let byte = await_step(&mut ours)?;
                if byte == b' ' {
                    break;
                }
                answer.push(byte);
            }
            log.line(format!(
                "signal {signal} from_parent={from_parent} request={with_request}: read {}",
                String::from_utf8_lossy(&answer)
            ));
            let answer = String::from_utf8_lossy(&answer);
            *slot = answer.parse().map_err(|e| format!("answer {answer:?}: {e}"))?;
        }
        Ok(())
    })();
    let status = wait_child(supervisor);
    let report = rest(&mut ours);
    log.line(format!(
        "supervisor side exited {status:?}, said {report:?}"
    ));
    outcome?;
    if status != Some(0) {
        return Err(format!("supervisor side failed: {status:?}: {report}"));
    }
    Ok(observed)
}

/// How a stray `SIGHUP` (one a process of the tree sends, as `kill -HUP 0`
/// would) reaches a supervisor whose signals are held back. On Darwin each
/// such `SIGHUP` is delivered with `si_pid` 0 (or a child's pid), as a kernel
/// signal is.
#[derive(Clone, Copy, Debug)]
enum StrayHangup {
    /// Alone.
    Alone,
    /// Then another process's `SIGUSR1`, before the supervisor waits.
    ThenUsr1,
    /// Another process's `SIGUSR1` first, then the `SIGHUP`.
    AfterUsr1,
    /// Then another process's `SIGTERM`.
    ThenTerm,
    /// Then a child of the supervisor exits (its `SIGCHLD`).
    ThenChildExit,
    /// The supervisor is stopped and continued (`SIGSTOP`, then another
    /// process's `SIGCONT`, as job control does) after the `SIGHUP` arrived.
    ThenStopAndContinue,
    /// The `SIGHUP` arrives while the supervisor is stopped; another process
    /// then continues it.
    WhileStopped,
}

/// A stray `SIGHUP` that waits while the supervisor's signals are blocked —
/// as they are between its waits — is not a terminal hangup, alone or with
/// whatever else is delivered with it: with a channel or without, the wait that consumes it
/// reads no request. The stray signals come from other processes than the
/// supervisor's parent (the test), as a tool's would.
///
/// @spec specs/CLI/server.md#signals-and-exit-status
#[test]
#[serial_test::serial(process_state)]
fn a_stray_hangup_that_waited_while_blocked_is_not_a_terminal_hangup() {
    logged(
        "a_stray_hangup_that_waited_while_blocked_is_not_a_terminal_hangup",
        |log| {
            let cases = [
                StrayHangup::Alone,
                StrayHangup::ThenUsr1,
                StrayHangup::AfterUsr1,
                StrayHangup::ThenTerm,
                StrayHangup::ThenChildExit,
                StrayHangup::ThenStopAndContinue,
                StrayHangup::WhileStopped,
            ];
            let mut misread = Vec::new();
            for case in cases {
                for channel in [true, false] {
                    let got = stray_hangup_read_as(log, case, channel)?;
                    log.line(format!("{case:?} channel={channel}: read as {got}"));
                    if got != 0 {
                        misread.push(format!("{case:?} (channel {channel}) read as {got}"));
                    }
                }
            }
            ensure!(
                log,
                misread.is_empty(),
                "a stray SIGHUP retires nothing: {misread:?}"
            );
            Ok(())
        },
    );
}

/// Run `case` against a forked supervisor side (with a channel or without);
/// the request its wait read.
fn stray_hangup_read_as(
    log: &crate::test_log::UnitLog,
    case: StrayHangup,
    with_channel: bool,
) -> Result<libc::c_int, String> {
    let channel = if with_channel {
        Some(StopChannel::new().map_err(|e| format!("stop channel: {e}"))?)
    } else {
        None
    };
    let fifo = channel.as_ref().map(|channel| channel.env().1.to_path_buf());
    let (mut ours, theirs) = UnixStream::pair().map_err(|e| e.to_string())?;
    let supervisor = fork_child(theirs, move |report| {
        let signals = DeferredSignals::new().map_err(|e| format!("defer: {e}"))?;
        let requests = match &fifo {
            Some(path) => Some(StopRequests(open_fifo(path).map_err(|e| e.to_string())?)),
            None => None,
        };
        step(report, b'r')?;
        // The stray signals have been sent: they wait, blocked.
        let mut child = None;
        if await_step(report)? == b'c' {
            // SAFETY: fork(2); the child only exits.
            let other = unsafe { libc::fork() };
            if other == 0 {
                // SAFETY: as above.
                unsafe { libc::_exit(0) }
            }
            if other == -1 {
                return Err(format!("fork: {}", io::Error::last_os_error()));
            }
            // It has exited (SIGCHLD posted), and is not reaped yet.
            // SAFETY: plain data, filled by the kernel.
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            // SAFETY: waits without reaping for our own child.
            if unsafe {
                libc::waitid(
                    libc::P_PID,
                    other as libc::id_t,
                    &mut info,
                    libc::WEXITED | libc::WNOWAIT,
                )
            } != 0
            {
                return Err(format!("waitid: {}", io::Error::last_os_error()));
            }
            child = Some(other);
        }
        let parent = unsafe { libc::getppid() };
        // Short: the stray signals are already pending, so the first wait
        // ends at once; a second one catches a signal the first did not
        // consume (Linux takes one per wait).
        let mut got = 0;
        // The terminal, if this test has one (it has not hung up).
        let mut hangup = Hangup::watch();
        for _ in 0..2 {
            let read = next_request(
                &signals,
                Duration::from_millis(200),
                parent,
                requests.as_ref(),
                &mut hangup,
            )
            .map_err(|e| format!("wait: {e}"))?;
            got = strongest(got, read);
        }
        if let Some(other) = child {
            // SAFETY: reaps our own child.
            unsafe { libc::waitpid(other, std::ptr::null_mut(), 0) };
        }
        write!(report, "{got}").map_err(|e| e.to_string())?;
        // Dropping the deferral would act on what is still pending.
        std::mem::forget(signals);
        Ok(())
    })?;
    let outcome = (|| {
        if await_step(&mut ours)? != b'r' {
            return Err("the supervisor side did not get ready".to_owned());
        }
        let stop = || -> Result<(), String> {
            // SAFETY: stops the child this test forked, and waits until it
            // has stopped (WUNTRACED reports it without reaping).
            unsafe {
                if libc::kill(supervisor, libc::SIGSTOP) != 0 {
                    return Err(format!("SIGSTOP: {}", io::Error::last_os_error()));
                }
                let mut status = 0;
                if libc::waitpid(supervisor, &mut status, libc::WUNTRACED) != supervisor
                    || !libc::WIFSTOPPED(status)
                {
                    return Err(format!("the supervisor side did not stop: {status}"));
                }
            }
            Ok(())
        };
        let mut next = b's';
        match case {
            StrayHangup::Alone => signal_from_another_process(supervisor, libc::SIGHUP)?,
            StrayHangup::ThenUsr1 => {
                signal_from_another_process(supervisor, libc::SIGHUP)?;
                signal_from_another_process(supervisor, libc::SIGUSR1)?;
            }
            StrayHangup::AfterUsr1 => {
                signal_from_another_process(supervisor, libc::SIGUSR1)?;
                signal_from_another_process(supervisor, libc::SIGHUP)?;
            }
            StrayHangup::ThenTerm => {
                signal_from_another_process(supervisor, libc::SIGHUP)?;
                signal_from_another_process(supervisor, libc::SIGTERM)?;
            }
            StrayHangup::ThenChildExit => {
                signal_from_another_process(supervisor, libc::SIGHUP)?;
                next = b'c';
            }
            StrayHangup::ThenStopAndContinue => {
                signal_from_another_process(supervisor, libc::SIGHUP)?;
                stop()?;
                signal_from_another_process(supervisor, libc::SIGCONT)?;
            }
            StrayHangup::WhileStopped => {
                stop()?;
                signal_from_another_process(supervisor, libc::SIGHUP)?;
                signal_from_another_process(supervisor, libc::SIGCONT)?;
            }
        }
        step(&mut ours, next)
    })();
    let status = wait_child(supervisor);
    let report = rest(&mut ours);
    log.line(format!(
        "{case:?} channel={with_channel}: supervisor side exited {status:?}, reported {report:?}"
    ));
    outcome?;
    if status != Some(0) {
        return Err(format!("supervisor side failed: {status:?}: {report}"));
    }
    report.trim().parse().map_err(|e| format!("report {report:?}: {e}"))
}

/// The channel's directory is private (0700) and its FIFO owner-only (0600)
/// whatever the umask: `tempfile` leaves a directory to the umask unless it
/// is given a mode, which under the usual 022 made it 0755, listable by any
/// local user. The umask here is the most permissive one, so the umask cannot
/// be what makes the modes right. (nextest runs each test in a process of
/// its own, so changing the process's umask affects no other test.)
#[test]
fn the_channel_directory_is_private_whatever_the_umask() {
    use std::os::unix::fs::PermissionsExt;
    logged(
        "the_channel_directory_is_private_whatever_the_umask",
        |log| {
            // SAFETY: umask(2) only swaps the process's file-mode mask.
            let previous = unsafe { libc::umask(0) };
            let channel = StopChannel::new();
            // SAFETY: as above, restoring the mask this test replaced.
            unsafe { libc::umask(previous) };
            let channel = channel.map_err(|e| format!("stop channel: {e}"))?;
            let fifo = channel.env().1.to_path_buf();
            let directory = fifo.parent().ok_or("the FIFO has a directory")?.to_path_buf();
            let mode = |path: &Path| {
                std::fs::metadata(path)
                    .map(|m| m.permissions().mode() & 0o777)
                    .map_err(|e| format!("stat {}: {e}", path.display()))
            };
            let directory_mode = mode(&directory)?;
            ensure!(
                log,
                directory_mode == 0o700,
                "the channel's directory is 0700 under umask 000: {directory_mode:o} ({})",
                directory.display()
            );
            let fifo_mode = mode(&fifo)?;
            ensure!(
                log,
                fifo_mode == 0o600,
                "the FIFO is 0600 under umask 000: {fifo_mode:o} ({})",
                fifo.display()
            );
            Ok(())
        },
    );
}

/// A command whose root exits while a process it started still runs is not
/// done yet: the supervisor (the subreaper that adopted that process) retires
/// it, and reports the run complete only once nothing it adopted is left.
/// The check runs in the supervisor's process as soon as the supervisor
/// returns: a process left running would still be there.
#[test]
#[serial_test::serial(process_state)]
fn a_run_is_complete_only_once_what_the_command_left_running_is_gone() {
    logged(
        "a_run_is_complete_only_once_what_the_command_left_running_is_gone",
        |log| {
            let dir = tempfile::tempdir().map_err(|e| format!("tempdir: {e}"))?;
            let left = dir.path().join("left");
            let script = format!("sleep 30 & echo $! > '{}'", left.display());
            let (mut ours, theirs) = UnixStream::pair().map_err(|e| e.to_string())?;
            let supervisor = fork_child(theirs, move |report| {
                let mut command = Command::new("sh");
                command.arg("-c").arg(&script).stdin(std::process::Stdio::null());
                let exit =
                    supervise_command(command, |_| {}).map_err(|e| format!("supervise: {e}"))?;
                let pid: libc::pid_t = std::fs::read_to_string(&left)
                    .map_err(|e| format!("read the pid the command left: {e}"))?
                    .trim()
                    .parse()
                    .map_err(|e| format!("parse the pid the command left: {e}"))?;
                // SAFETY: probes the process the command left behind.
                let running = unsafe { libc::kill(pid, 0) } == 0;
                if running {
                    // SAFETY: ends that process, so the test leaves nothing behind.
                    unsafe { libc::kill(pid, libc::SIGKILL) };
                }
                write!(
                    report,
                    "code {} {:?}; {pid} running: {running}",
                    exit.code, exit.retirement
                )
                .map_err(|e| e.to_string())?;
                if running || exit.code != 0 || exit.retirement != RetirementState::Complete {
                    return Err("the run was reported before what it left was gone".to_owned());
                }
                Ok(())
            })?;
            let status = wait_child(supervisor);
            let report = rest(&mut ours);
            log.line(format!(
                "supervisor side exited {status:?}, reported {report:?}"
            ));
            ensure!(
                log,
                status == Some(0),
                "the run is complete once nothing is left: {report}"
            );
            Ok(())
        },
    );
}
