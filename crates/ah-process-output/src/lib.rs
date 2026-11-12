// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Collect a child process's output without panicking under transient
//! resource exhaustion (agent-harbor #679, #681).
//!
//! std's [`Command::output`] and [`Child::wait_with_output`] read a child's
//! stdout and stderr, when both are pipes, through poll(2), and unwrap the
//! result (`library/std/src/process.rs`, `Child::wait_with_output`, and
//! `library/std/src/sys/process/mod.rs`, `output`, in rustc 1.94.1). On a
//! host short of memory poll fails with EAGAIN, the unwrap panics, and a
//! release build (`panic = "abort"`) dies with exit 134, taking a long-lived
//! process such as the `ah` wrapper and its sessions down with it.
//!
//! This crate provides drop-in replacements:
//!
//! - [`ReliableOutput::reliable_output`] for [`Command::output`];
//! - [`ReliableWaitWithOutput::reliable_wait_with_output`] for
//!   [`Child::wait_with_output`].
//!
//! They read stdout on the calling thread and stderr on a second one, so no
//! poll is involved, and they start the process and the reader thread with a
//! bounded, jittered retry on EAGAIN and ENOMEM ([`retry_transient`]). Every
//! failure is returned as an [`io::Error`]; nothing panics.
//!
//! The workspace's `clippy.toml` disallows the std methods, so new code goes
//! through these.

use std::io::{self, ErrorKind, Read};
use std::process::{Child, Command, Output, Stdio};
use std::time::Duration;

/// [`Command::output`] without a poll-based read (see the crate
/// documentation).
pub trait ReliableOutput {
    /// Run the command to completion and collect its output, as
    /// [`Command::output`] does: a stream the command does not configure is
    /// `/dev/null` for stdin and a pipe for stdout and stderr, and a
    /// configured one is used as it is.
    ///
    /// Unlike [`Command::output`], those defaults stay configured on the
    /// command, so a later `spawn` or `status` of the same command gets them
    /// too.
    ///
    /// stderr's reader thread is started before the process, so a thread
    /// that cannot be started (see [`retry_transient`]) fails the call with
    /// nothing run. The process is started with [`spawn`].
    fn reliable_output(&mut self) -> io::Result<Output>;
}

/// [`Child::wait_with_output`] without a poll-based read (see the crate
/// documentation).
pub trait ReliableWaitWithOutput {
    /// Close the child's stdin pipe, if it has one, read its stdout and
    /// stderr pipes to the end, and wait for it to exit, as
    /// [`Child::wait_with_output`] does.
    ///
    /// When both are pipes, stderr is read on a second thread, started with
    /// [`retry_transient`]. The child is already running, so if that thread
    /// cannot be started it is killed and waited for (nothing would read its
    /// stderr, and it could block on a full pipe forever), and the error is
    /// returned. [`ReliableOutput::reliable_output`] avoids that by starting
    /// the thread first. A failed read is returned after the child has
    /// exited, its other stream read to the end.
    fn reliable_wait_with_output(self) -> io::Result<Output>;
}

impl ReliableOutput for Command {
    fn reliable_output(&mut self) -> io::Result<Output> {
        let Some(configured) = configured_streams(self) else {
            // The streams the caller configured cannot be told apart from
            // the ones it left to the default, so std's own `output` is the
            // only way to keep its semantics. Unreachable on Unix while
            // the unit tests pass (`configured_streams_reads_the_debug_form`).
            #[allow(clippy::disallowed_methods)] // the fallback described above
            return self.output();
        };
        // std's defaults for `output` (`setup_io` in
        // `library/std/src/sys/process/unix/common.rs`).
        if configured.stdin == Setting::Unset {
            self.stdin(Stdio::null());
        }
        if configured.stdout == Setting::Unset {
            self.stdout(Stdio::piped());
        }
        if configured.stderr == Setting::Unset {
            self.stderr(Stdio::piped());
        }
        // A second reader is needed only when both streams are pipes; std
        // reads a single pipe on the calling thread, and so does `collect`.
        let piped = |setting| matches!(setting, Setting::Unset | Setting::Pipe);
        if !(piped(configured.stdout) && piped(configured.stderr)) {
            return collect(spawn(self)?, None);
        }
        let reader = StderrReader::start()?;
        match spawn(self) {
            Ok(child) => collect(child, Some(reader)),
            Err(error) => {
                let _ = reader.read(None);
                Err(error)
            }
        }
    }
}

impl ReliableWaitWithOutput for Child {
    fn reliable_wait_with_output(self) -> io::Result<Output> {
        collect(self, None)
    }
}

/// Collect `child`'s output (see [`ReliableWaitWithOutput`]), with
/// `reader`, if given, reading stderr.
fn collect(mut child: Child, reader: Option<StderrReader>) -> io::Result<Output> {
    drop(child.stdin.take());
    let (stdout, stderr) = match (child.stdout.take(), child.stderr.take()) {
        (Some(stdout), Some(stderr)) => {
            let reader = match reader.map_or_else(StderrReader::start, Ok) {
                Ok(reader) => reader,
                Err(error) => {
                    drop(stdout);
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(error);
                }
            };
            // stderr goes to its reader before stdout is read, so the two
            // are drained together and neither pipe can fill up.
            let reader = reader.hand(Some(stderr));
            let stdout = read_all(stdout);
            (stdout, reader.join())
        }
        (stdout, stderr) => {
            if let Some(reader) = reader {
                let _ = reader.read(None);
            }
            (
                stdout.map_or_else(|| Ok(Vec::new()), read_all),
                stderr.map_or_else(|| Ok(Vec::new()), read_all),
            )
        }
    };
    let status = child.wait()?;
    Ok(Output {
        status,
        stdout: stdout?,
        stderr: stderr?,
    })
}

/// A thread, started ahead of need, that reads one child's stderr to the
/// end once it is handed the pipe.
struct StderrReader {
    pipe: std::sync::mpsc::Sender<Option<std::process::ChildStderr>>,
    thread: std::thread::JoinHandle<io::Result<Vec<u8>>>,
}

impl StderrReader {
    /// The reader's stack: it only moves bytes into a heap buffer, and a
    /// small stack is easier to find on a host short of memory than the
    /// 2 MiB default.
    const STACK: usize = 64 * 1024;

    /// Start the thread, with [`retry_transient`].
    fn start() -> io::Result<Self> {
        let (pipe, receiver) = std::sync::mpsc::channel();
        // The receiver is handed over through a shared slot rather than
        // moved into the closure: a failed thread start drops the closure,
        // and the retry needs the receiver again.
        let slot = std::sync::Arc::new(std::sync::Mutex::new(Some(receiver)));
        let thread = retry_transient(
            || {
                let slot = std::sync::Arc::clone(&slot);
                std::thread::Builder::new()
                    .name("ah-process-output-stderr".to_string())
                    .stack_size(Self::STACK)
                    .spawn(move || {
                        let receiver = slot.lock().ok().and_then(|mut slot| slot.take());
                        match receiver.and_then(|receiver| receiver.recv().ok()).flatten() {
                            Some(stderr) => read_all(stderr),
                            None => Ok(Vec::new()),
                        }
                    })
            },
            std::thread::sleep,
        )?;
        Ok(Self { pipe, thread })
    }

    /// Hand the thread `stderr` (`None`: there is nothing to read); it
    /// starts reading at once.
    fn hand(self, stderr: Option<std::process::ChildStderr>) -> Handed {
        let _ = self.pipe.send(stderr);
        Handed(self.thread)
    }

    /// Hand the thread `stderr` and wait for what it read.
    fn read(self, stderr: Option<std::process::ChildStderr>) -> io::Result<Vec<u8>> {
        self.hand(stderr).join()
    }
}

/// A [`StderrReader`] that has its pipe.
struct Handed(std::thread::JoinHandle<io::Result<Vec<u8>>>);

impl Handed {
    /// What the thread read.
    fn join(self) -> io::Result<Vec<u8>> {
        self.0
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("the stderr reader panicked")))
    }
}

/// [`Command::spawn`], retried with [`retry_transient`] while the system is
/// out of processes or memory for a moment. A start that fails transiently
/// runs nothing of the child's program, so a retry cannot run it twice.
pub fn spawn(command: &mut Command) -> io::Result<Child> {
    retry_transient(|| command.spawn(), std::thread::sleep)
}

/// All of `pipe`, which is then dropped: on a failed read the child gets
/// EPIPE or SIGPIPE on its next write instead of blocking on a full pipe.
fn read_all(mut pipe: impl Read) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    pipe.read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Which of a command's streams its caller configured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Configured {
    stdin: Setting,
    stdout: Setting,
    stderr: Setting,
}

/// How a command's caller configured one of its streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Setting {
    /// Left to the default.
    Unset,
    /// `Stdio::piped()`.
    Pipe,
    /// Anything else: null, inherit, a file or another process's pipe.
    Other,
}

/// How `command` configures its streams, or `None` where that cannot be
/// told.
///
/// std has no getter for a command's stdio. On Unix its alternate `Debug`
/// form (`{:#?}`, `library/std/src/sys/process/unix/common.rs`) lists each
/// configured stream as a field of its own, `stdin: Some(..)`, on a line of
/// its own indented by four spaces, its value (`MakePipe` for a pipe) on the
/// next line; an argument or environment value is printed escaped, so it can
/// never start such a line. A form that does not
/// start with `Command {` (a std that changed it, or another platform) gives
/// `None`.
fn configured_streams(command: &Command) -> Option<Configured> {
    if !cfg!(unix) {
        return None;
    }
    let form = format!("{command:#?}");
    if !form.starts_with("Command {\n    program: ") {
        return None;
    }
    let lines: Vec<&str> = form.lines().collect();
    let field = |name: &str| {
        let start = format!("    {name}: Some(");
        match lines.iter().position(|line| *line == start) {
            None => Setting::Unset,
            Some(at) if lines.get(at + 1).map(|v| v.trim()) == Some("MakePipe,") => Setting::Pipe,
            Some(_) => Setting::Other,
        }
    };
    Some(Configured {
        stdin: field("stdin"),
        stdout: field("stdout"),
        stderr: field("stderr"),
    })
}

/// How many times a process or thread is started before a transient
/// failure is reported.
pub const START_ATTEMPTS: u32 = 6;

/// A fraction in [0, 1), different from call to call and process to process.
fn jitter() -> f64 {
    use std::hash::{BuildHasher, Hasher};
    let random = std::collections::hash_map::RandomState::new().build_hasher().finish();
    (random >> 11) as f64 / (1_u64 << 53) as f64
}

/// Whether `error` is one the system recovers from by itself: EAGAIN, out
/// of processes or threads for a moment, or ENOMEM.
pub fn is_transient(error: &io::Error) -> bool {
    matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::OutOfMemory)
}

/// Run `attempt` until it succeeds, fails for good, or has failed
/// transiently ([`is_transient`]) [`START_ATTEMPTS`] times, passing `pause`
/// a jittered exponential backoff (10 ms doubling, plus up to half again:
/// under half a second in all) between attempts.
///
/// Meant for starting a process or a thread, which either happens or does
/// not; an operation that can fail halfway must not be retried this way.
pub fn retry_transient<T>(
    mut attempt: impl FnMut() -> io::Result<T>,
    mut pause: impl FnMut(Duration),
) -> io::Result<T> {
    let mut failures = 0;
    loop {
        match attempt() {
            Err(error) if is_transient(&error) && failures + 1 < START_ATTEMPTS => {
                let base = Duration::from_millis(10) * 2_u32.pow(failures);
                pause(base + base.mul_f64(jitter() / 2.0));
                failures += 1;
            }
            outcome => return outcome,
        }
    }
}

#[cfg(test)]
mod transient_tests {
    use super::*;

    fn eagain() -> io::Error {
        io::Error::from_raw_os_error(11)
    }

    /// A start that fails with EAGAIN a few times, then succeeds, succeeds
    /// after a growing pause each time.
    #[test]
    fn a_start_failing_with_eagain_then_succeeding_succeeds() {
        let mut calls = 0;
        let mut pauses = Vec::new();
        let outcome = retry_transient(
            || {
                calls += 1;
                if calls <= 3 { Err(eagain()) } else { Ok(calls) }
            },
            |pause| pauses.push(pause),
        );
        assert_eq!(outcome.expect("the fourth attempt"), 4);
        assert_eq!(pauses.len(), 3, "{pauses:?}");
        assert!(
            pauses.windows(2).all(|pair| pair[0] < pair[1]),
            "backing off: {pauses:?}"
        );
        assert!(pauses[0] >= Duration::from_millis(10), "{pauses:?}");
    }

    /// A start that keeps failing with EAGAIN is reported as that error,
    /// after a bounded number of attempts and under half a second of pauses.
    #[test]
    fn a_start_that_keeps_failing_is_reported() {
        let mut calls = 0;
        let mut pauses = Vec::new();
        let outcome: io::Result<()> = retry_transient(
            || {
                calls += 1;
                Err(eagain())
            },
            |pause| pauses.push(pause),
        );
        assert_eq!(
            outcome.expect_err("still failing").kind(),
            ErrorKind::WouldBlock
        );
        assert_eq!(calls, START_ATTEMPTS);
        let total: Duration = pauses.iter().sum();
        assert!(total < Duration::from_millis(500), "{pauses:?}");
    }

    /// ENOMEM is retried like EAGAIN.
    #[test]
    fn out_of_memory_is_transient() {
        assert!(is_transient(&io::Error::from(ErrorKind::OutOfMemory)));
        assert!(is_transient(&eagain()));
        assert!(!is_transient(&io::Error::from(ErrorKind::PermissionDenied)));
    }

    /// Any other failure is reported at once.
    #[test]
    fn a_lasting_failure_is_not_retried() {
        let mut calls = 0;
        let outcome: io::Result<()> = retry_transient(
            || {
                calls += 1;
                Err(io::Error::from(ErrorKind::NotFound))
            },
            |_| panic!("no pause for a lasting failure"),
        );
        assert_eq!(outcome.expect_err("not found").kind(), ErrorKind::NotFound);
        assert_eq!(calls, 1);
    }
}

#[cfg(all(test, unix))]
mod output_tests {
    use super::*;

    fn sh(script: &str) -> Command {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        command
    }

    /// The std form this crate reads is the one it expects: a toolchain
    /// that changes it fails here, not by silently falling back.
    #[test]
    fn configured_streams_reads_the_debug_form() {
        use Setting::{Other, Pipe, Unset};
        let none = Configured {
            stdin: Unset,
            stdout: Unset,
            stderr: Unset,
        };
        assert_eq!(configured_streams(&sh("true")), Some(none));
        let mut command = sh("true");
        command.stdout(Stdio::null());
        assert_eq!(
            configured_streams(&command),
            Some(Configured {
                stdout: Other,
                ..none
            })
        );
        let mut command = sh("true");
        command.stdin(Stdio::inherit()).stderr(Stdio::piped());
        command.current_dir("/").env("STDOUT_LIKE", "\n    stdout: Some(x)");
        assert_eq!(
            configured_streams(&command),
            Some(Configured {
                stdin: Other,
                stderr: Pipe,
                ..none
            })
        );
    }

    /// An argument that looks like a configured stream is not one.
    #[test]
    fn an_argument_cannot_pose_as_a_stream() {
        let mut command = Command::new("echo");
        command
            .arg("\n    stdin: Some(\n        MakePipe,\n    ),")
            .arg("    stderr: Some(Null)");
        let none = Configured {
            stdin: Setting::Unset,
            stdout: Setting::Unset,
            stderr: Setting::Unset,
        };
        assert_eq!(configured_streams(&command), Some(none));
    }

    #[test]
    fn collects_stdout_stderr_and_status() {
        let output = sh("echo out; echo err >&2; exit 3").reliable_output().expect("output");
        assert_eq!(output.stdout, b"out\n");
        assert_eq!(output.stderr, b"err\n");
        assert_eq!(output.status.code(), Some(3));
    }

    /// What the child sees on each stream: a character device (/dev/null),
    /// a pipe, or something else, and what stdin holds.
    const PROBE: &str = "for fd in 0 1 2; do \
                           if [ -p /dev/fd/$fd ]; then t=pipe; \
                           elif [ -c /dev/fd/$fd ]; then t=char; else t=other; fi; \
                           echo \"$fd:$t\" >&2; done; \
                         echo \"stdin:$(cat)\"";

    /// The streams the child gets are the ones `Command::output` gives it,
    /// with nothing configured and with each stream configured.
    #[test]
    fn streams_match_std_output() {
        type Configure = fn(&mut Command);
        let cases: [(&str, Configure); 4] = [
            ("nothing configured", |_| {}),
            ("stdin piped", |c| {
                c.stdin(Stdio::piped());
            }),
            ("stdout null", |c| {
                c.stdout(Stdio::null());
            }),
            ("stderr null", |c| {
                c.stderr(Stdio::null());
            }),
        ];
        for (case, configure) in cases {
            let mut ours = sh(PROBE);
            configure(&mut ours);
            let mut std = sh(PROBE);
            configure(&mut std);
            let ours = ours.reliable_output().expect("reliable_output");
            #[allow(clippy::disallowed_methods)] // the reference behaviour
            let std = std.output().expect("output");
            assert_eq!(
                (ours.status.code(), &ours.stdout, &ours.stderr),
                (std.status.code(), &std.stdout, &std.stderr),
                "{case}"
            );
        }
        // And the default stdin is /dev/null, not a pipe or the parent's.
        let output = sh(PROBE).reliable_output().expect("output");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("0:char"),
            "{output:?}"
        );
    }

    /// A configured stream is left as it is.
    #[test]
    fn a_configured_stream_is_kept() {
        let mut command = sh("echo out; echo err >&2");
        command.stdout(Stdio::null());
        let output = command.reliable_output().expect("output");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert_eq!(output.stderr, b"err\n");

        let dir = tempfile::tempdir().expect("temp dir");
        let input = dir.path().join("input");
        std::fs::write(&input, "from a file\n").expect("input");
        let mut command = sh("cat");
        command.stdin(std::fs::File::open(&input).expect("open input"));
        assert_eq!(
            command.reliable_output().expect("output").stdout,
            b"from a file\n"
        );
    }

    /// Both streams far past a pipe's buffer, interleaved: neither read
    /// blocks the other.
    #[test]
    fn large_interleaved_output_does_not_deadlock() {
        let output = sh("i=0; while [ $i -lt 20000 ]; do \
                          echo 0123456789012345678901234567890123456789; \
                          echo abcdefghijabcdefghijabcdefghijabcdefghij >&2; \
                          i=$((i+1)); done")
        .reliable_output()
        .expect("output");
        assert_eq!(output.stdout.len(), 41 * 20000);
        assert_eq!(output.stderr.len(), 41 * 20000);
    }

    /// A program that cannot be started is an error, reported at once.
    #[test]
    fn a_missing_program_is_an_error() {
        let error = Command::new("/nonexistent/ah-process-output-test")
            .reliable_output()
            .expect_err("no such program");
        assert_eq!(error.kind(), ErrorKind::NotFound);
    }

    /// `reliable_wait_with_output` closes stdin and reads only the streams
    /// that are pipes.
    #[test]
    fn wait_with_output_reads_the_piped_streams() {
        let child = sh("cat; echo err >&2")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn");
        let output = child.reliable_wait_with_output().expect("output");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        assert!(output.status.success());

        let child = sh("echo out")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn");
        let output = child.reliable_wait_with_output().expect("output");
        assert!(output.stdout.is_empty() && output.stderr.is_empty());
    }
}
