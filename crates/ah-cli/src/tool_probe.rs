// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Bounded probes of installed tools (`gh --version`, `tmux -V`, `node
//! --version`, an agent's `--version`).
//!
//! A probe is a hint, and a tool that never answers it (a wrapper waiting on a
//! lock, a version manager's shim prompting for an install, a hung Node
//! launcher) must not hang the command that asked. Every probe here runs
//! through [`ah_proc_contain::bounded_output::probe_output`]: past its limit
//! the tool — on Unix with its whole process group — is killed, and the probe
//! answers `None` with a warning naming the command line.

use std::process::{Command, Output};
use std::time::Duration;

pub(crate) use ah_proc_contain::bounded_output::VERSION_PROBE_TIMEOUT;

/// Run `command` as a probe bounded by [`VERSION_PROBE_TIMEOUT`]; `None` when
/// it cannot be started or does not answer in time.
pub(crate) fn probe_tool(command: Command) -> Option<Output> {
    probe_tool_within(command, VERSION_PROBE_TIMEOUT)
}

/// [`probe_tool`] with an explicit limit.
pub(crate) fn probe_tool_within(command: Command, timeout: Duration) -> Option<Output> {
    match ah_proc_contain::bounded_output::probe_output(command, timeout) {
        Ok(output) => Some(output),
        Err(error) if error.is_not_found() => {
            tracing::debug!(error = %error, "probed tool is not installed");
            None
        }
        Err(error) => {
            tracing::warn!(error = %error, "probe of an installed tool failed; treating it as unavailable");
            None
        }
    }
}

/// Whether a [`probe_tool`] of `command` exits successfully.
pub(crate) fn probe_tool_succeeds(command: Command) -> bool {
    probe_tool(command).is_some_and(|output| output.status.success())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    #[serial_test::parallel(env)]
    fn a_tool_that_answers_is_returned() {
        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg("echo 'tool 1.2.3'");
        let output = probe_tool(command).expect("the tool answers");
        assert_eq!(String::from_utf8_lossy(&output.stdout), "tool 1.2.3\n");
        let mut failing = Command::new("/bin/sh");
        failing.arg("-c").arg("exit 2");
        assert!(!probe_tool_succeeds(failing));
        assert!(probe_tool(Command::new("/nonexistent/ah-cli-tool-probe")).is_none());
    }

    /// A tool that never answers is abandoned at the limit, with its payload.
    #[test]
    #[serial_test::parallel(env)]
    fn a_hung_tool_is_unavailable_within_the_limit() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = dir.path().join("payload.pid");
        let mut command = Command::new("/bin/sh");
        // CAREFUL: the payload records its OWN pid, as its first act, before
        // it `exec`s the sleep. The obvious shim -- `sleep 600 & echo $! >
        // file` -- has the parent record the pid in a SECOND step, after the
        // fork, and the probe below abandons that parent at its 300 ms limit
        // whatever it is doing. Killed in the window between the fork and the
        // `echo`, the payload exists but is unrecorded, and the read below
        // then fails outright on a file nobody will ever write. That is not
        // hypothetical: it is how this test failed on a loaded CI host, as
        // `Os { code: 2, kind: NotFound }` out of that read. A payload that
        // writes its own pid has the record in place whatever happens to its
        // parent, which is what makes waiting for the file meaningful: late
        // it can be, absent it cannot.
        command.arg("-c").arg(format!(
            "sh -c 'echo $$ > \"{}\"; exec sleep 600' & wait",
            pid_file.display()
        ));
        let started = Instant::now();
        assert!(probe_tool_within(command, Duration::from_millis(300)).is_none());
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
        // The payload writes its pid concurrently with the probe's limit, so
        // the file can legitimately be a moment late. Require it to PARSE
        // rather than merely exist: `echo` writes it in one call, but a
        // reader that is allowed to accept whatever is there can still read
        // an empty file between the create and the write.
        let payload: libc::pid_t = {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                if let Some(pid) = std::fs::read_to_string(&pid_file)
                    .ok()
                    .and_then(|text| text.trim().parse::<libc::pid_t>().ok())
                {
                    break pid;
                }
                assert!(
                    Instant::now() < deadline,
                    "the shim recorded no payload within the wait"
                );
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        let gone_by = Instant::now() + Duration::from_secs(10);
        // SAFETY: signal 0 only checks for existence.
        while unsafe { libc::kill(payload, 0) } == 0 && Instant::now() < gone_by {
            std::thread::sleep(Duration::from_millis(20));
        }
        // SAFETY: as above.
        assert_ne!(
            unsafe { libc::kill(payload, 0) },
            0,
            "the payload {payload} survived"
        );
    }
}
