// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Running a short-lived probe command (`<binary> --version`) with a hard time
//! limit.
//!
//! [`std::process::Command::output`] waits for as long as the child takes. A
//! probe of an installed tool is a hint, and a tool that never answers it (a
//! wrapper waiting on a lock, an updater prompt, a hung Node shim) must not
//! hang the caller with it. [`output_within`] collects the same
//! [`Output`](std::process::Output) but gives up at a deadline:
//!
//! - On Unix the probe runs as the leader of a process group of its own, so a
//!   timeout kills the whole group with `SIGKILL` — the npm or shell shim *and*
//!   the payload it started, which otherwise would keep running and keep the
//!   output pipes open. A member that left the group (`setsid`) is not
//!   reached; that is the limit of a process-group boundary.
//! - On other platforms the direct child is killed.
//!
//! The deadline covers both the exit and the end of output: a shim that exits
//! while a grandchild keeps its stdout open is timed out too.
//!
//! # Identity
//!
//! The group is signalled only while its leader is this process's own child
//! that has not been reaped: the pipes are drained before the child is waited
//! for, and a `try_wait` that reports it still running reaps nothing. Until it
//! is reaped its PID — the group's ID — cannot be recycled, so the signal
//! cannot reach an unrelated group.

use std::io::Read;
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// How often the leader's exit is polled once its output has ended.
const EXIT_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Why [`output_within`] returned no output.
#[derive(Debug, thiserror::Error)]
pub enum BoundedOutputError {
    /// The command could not be started.
    #[error("failed to start the command: {0}")]
    Spawn(#[source] std::io::Error),

    /// The command did not exit (and close its output) within the limit; it,
    /// and on Unix its process group, was killed and reaped.
    #[error("the command did not finish within {}s and was killed", .0.as_secs_f64())]
    TimedOut(Duration),

    /// Waiting for the command's exit failed.
    #[error("failed to wait for the command: {0}")]
    Wait(#[source] std::io::Error),
}

/// Run `command` with stdin from `/dev/null` and stdout/stderr captured, and
/// return its [`Output`] if it exits and closes both streams within `timeout`.
///
/// Past `timeout` the command (and on Unix its process group) is killed with
/// `SIGKILL`, the direct child reaped, and [`BoundedOutputError::TimedOut`]
/// returned. The call returns within `timeout` plus the time the kill and the
/// reap take.
///
/// `command`'s stdio and, on Unix, process group are overridden.
pub fn output_within(
    mut command: Command,
    timeout: Duration,
) -> Result<Output, BoundedOutputError> {
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    let deadline = Instant::now() + timeout;
    let mut child = command.spawn().map_err(BoundedOutputError::Spawn)?;

    // Drain both pipes on helper threads so a chatty child cannot block on a
    // full pipe. A reader ends when every holder of its pipe has closed it;
    // after a group kill that is everyone but a member that left the group.
    let (sender, receiver) = mpsc::channel::<(usize, Vec<u8>)>();
    let mut pending = 0usize;
    let streams: [Option<Box<dyn Read + Send>>; 2] = [
        child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>),
        child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>),
    ];
    for (index, stream) in streams.into_iter().enumerate() {
        let Some(mut stream) = stream else { continue };
        let sender = sender.clone();
        let spawned = std::thread::Builder::new().name("bounded-output-reader".to_string()).spawn(
            move || {
                let mut buffer = Vec::new();
                // A read error ends the stream; whatever arrived is kept.
                let _ = stream.read_to_end(&mut buffer);
                let _ = sender.send((index, buffer));
            },
        );
        match spawned {
            Ok(_) => pending += 1,
            Err(error) => {
                kill_and_reap(&mut child);
                return Err(BoundedOutputError::Spawn(error));
            }
        }
    }
    drop(sender);

    let mut collected: [Vec<u8>; 2] = [Vec::new(), Vec::new()];
    while pending > 0 {
        match receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok((index, buffer)) => {
                collected[index] = buffer;
                pending -= 1;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                kill_and_reap(&mut child);
                return Err(BoundedOutputError::TimedOut(timeout));
            }
            // Every reader has reported (or died); nothing more will arrive.
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let [stdout, stderr] = collected;
                return Ok(Output {
                    status,
                    stdout,
                    stderr,
                });
            }
            Ok(None) if Instant::now() >= deadline => {
                kill_and_reap(&mut child);
                return Err(BoundedOutputError::TimedOut(timeout));
            }
            Ok(None) => std::thread::sleep(EXIT_POLL_INTERVAL),
            Err(error) => {
                kill_and_reap(&mut child);
                return Err(BoundedOutputError::Wait(error));
            }
        }
    }
}

/// Kill `child` — on Unix its whole process group first — and reap it.
///
/// Called only while `child` has not been reaped (see the module
/// documentation), so its PID still names its group.
fn kill_and_reap(child: &mut Child) {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if let Ok(leader) = libc::pid_t::try_from(child.id()) {
        if leader > 1 {
            // SAFETY: `leader` is this process's unreaped child and the leader
            // of the group it was spawned into (`process_group(0)`), so the
            // group ID names no other group. A group whose members have all
            // exited answers ESRCH (Linux) or EPERM (Darwin, zombies only);
            // either way there is nothing left to signal.
            unsafe {
                libc::kill(-leader, libc::SIGKILL);
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn shell(script: &str) -> Command {
        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg(script);
        command
    }

    fn process_alive(pid: i32) -> bool {
        // SAFETY: signal 0 only checks for existence and permission.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    #[test]
    fn a_prompt_answer_is_returned() {
        let output = output_within(
            shell("echo 'tool 1.2.3'; echo warn >&2; exit 3"),
            Duration::from_secs(30),
        )
        .expect("the command answers");
        assert_eq!(String::from_utf8_lossy(&output.stdout), "tool 1.2.3\n");
        assert_eq!(String::from_utf8_lossy(&output.stderr), "warn\n");
        assert_eq!(output.status.code(), Some(3));
    }

    #[test]
    fn a_missing_binary_is_a_spawn_error() {
        let error = output_within(
            Command::new("/nonexistent/agent-harbor-probe"),
            Duration::from_secs(5),
        )
        .expect_err("nothing to run");
        match error {
            BoundedOutputError::Spawn(source) => {
                assert_eq!(source.kind(), std::io::ErrorKind::NotFound);
            }
            other => panic!("expected a spawn error, got {other:?}"),
        }
    }

    /// A shim that starts a payload and waits on it — the shape of an npm
    /// launcher whose payload hangs — is timed out promptly, and both the shim
    /// and the payload are killed.
    #[test]
    fn a_hung_probe_and_its_grandchild_are_killed_at_the_deadline() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = dir.path().join("grandchild.pid");
        let script = format!(
            "sleep 600 & echo $! > '{}'; wait",
            pid_file.to_string_lossy()
        );
        let started = Instant::now();
        let error =
            output_within(shell(&script), Duration::from_millis(500)).expect_err("the probe hangs");
        let elapsed = started.elapsed();
        assert!(
            matches!(error, BoundedOutputError::TimedOut(limit) if limit == Duration::from_millis(500)),
            "expected a timeout, got {error:?}"
        );
        assert!(
            elapsed < Duration::from_secs(10),
            "returned after {elapsed:?}"
        );

        let grandchild: i32 = std::fs::read_to_string(&pid_file)
            .expect("the shim recorded its payload")
            .trim()
            .parse()
            .expect("a pid");
        // The payload was reparented when the shim died; give the kernel a
        // moment to deliver the group SIGKILL and its new parent to reap it.
        let gone_by = Instant::now() + Duration::from_secs(10);
        while process_alive(grandchild) && Instant::now() < gone_by {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !process_alive(grandchild),
            "the payload {grandchild} survived the probe's timeout"
        );
    }

    /// A shim that exits at once while a background payload keeps stdout open
    /// is timed out too (and the payload killed), rather than waiting for the
    /// payload to close the pipe.
    #[test]
    fn an_exited_shim_whose_payload_holds_the_pipe_is_timed_out() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = dir.path().join("payload.pid");
        let script = format!(
            "sleep 600 & echo $! > '{}'; exit 0",
            pid_file.to_string_lossy()
        );
        let started = Instant::now();
        let error = output_within(shell(&script), Duration::from_millis(500))
            .expect_err("the payload holds stdout open");
        assert!(
            matches!(error, BoundedOutputError::TimedOut(_)),
            "got {error:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(10));
        let payload: i32 = std::fs::read_to_string(&pid_file)
            .expect("the shim recorded its payload")
            .trim()
            .parse()
            .expect("a pid");
        let gone_by = Instant::now() + Duration::from_secs(10);
        while process_alive(payload) && Instant::now() < gone_by {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !process_alive(payload),
            "the payload {payload} survived the probe's timeout"
        );
    }
}
