// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Deadline-bounded `Command::output()` for tests that drive `ah agent sandbox`.
//!
//! # Why
//!
//! `std::process::Command::output()` waits for the child **forever**. That is
//! fine when the child always terminates, but `ah agent sandbox` talks to a
//! shared AgentHarborFS mount, and a mount whose filesystem host has stopped
//! answering blocks its clients inside the kernel with no timeout of their own.
//! When that happened the test inherited the hang: nextest's per-test
//! `terminate-after` was the only thing that ended it, so ~20 cases in
//! `sandbox_workspace_agentharborfs_windows` each burned a full 720-second budget and
//! reported an anonymous `TIMEOUT` with no output — four hours of a twelve-hour
//! suite, and not one byte of evidence about what they were waiting on.
//!
//! Bounding the wait here means the same wedge surfaces in seconds as a panic
//! that names the command, the elapsed time, and everything the child managed
//! to print before it stalled. The production-side bound lives in
//! `ah_fs_snapshots::mount_probe`; this is the belt-and-braces net for anything
//! *else* the child might block on.
//!
//! # Draining
//!
//! stdout and stderr are drained on dedicated threads. Waiting on a child while
//! its pipes fill is a classic self-inflicted deadlock — the child blocks
//! writing, the parent blocks waiting — and it would defeat the timeout for the
//! most interesting case (a chatty child).

#![allow(dead_code)] // Each test binary uses the subset it needs.

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use wait_timeout::ChildExt;

/// Default bound for one `ah agent sandbox` invocation in these tests.
///
/// Generous: the heaviest case in the suite fetches `csources_v3` and compiles
/// it with mingw inside the sandbox. Individual call sites that know they are
/// heavier pass their own bound via [`output_within`].
pub const DEFAULT_SANDBOX_TIMEOUT: Duration = Duration::from_secs(600);

/// Captured result of a bounded child run.
pub struct BoundedOutput {
    pub status_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// Run `cmd` to completion, panicking with a diagnostic if it outlives
/// `timeout` instead of hanging the test until nextest kills it.
///
/// The child is killed (and reaped) before panicking so a timed-out case
/// cannot leave an `ah.exe` behind to interfere with the rest of the run.
pub fn output_within(mut cmd: Command, timeout: Duration) -> BoundedOutput {
    let rendered = format!("{cmd:?}");
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap_or_else(|e| panic!("spawn {rendered}: {e}"));

    // Drain both pipes concurrently; see the module docs on why waiting
    // without draining is a deadlock.
    fn drain<R: Read + Send + 'static>(pipe: Option<R>) -> std::thread::JoinHandle<String> {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut buf);
            }
            String::from_utf8_lossy(&buf).into_owned()
        })
    }
    let stdout_handle = drain(child.stdout.take());
    let stderr_handle = drain(child.stderr.take());

    let started = Instant::now();
    let status = child
        .wait_timeout(timeout)
        .unwrap_or_else(|e| panic!("waiting for {rendered}: {e}"));

    let Some(status) = status else {
        // Kill first so the drain threads see EOF and we can report what the
        // child had produced before it stalled.
        let _ = child.kill();
        let _ = child.wait();
        let stdout = stdout_handle.join().unwrap_or_default();
        let stderr = stderr_handle.join().unwrap_or_default();
        panic!(
            "child did not exit within {timeout:?} (waited {:?}) and was killed.\n\
             command: {rendered}\n\
             This is almost always a wedged AgentHarborFS mount: the child is blocked in the \
             filesystem driver because the host serving \
             `%LOCALAPPDATA%\\AgentHarbor\\agentharborfs` stopped answering. Check for a stale \
             or suspended `agentharborfs-winfsp-host.exe`.\n\
             --- stdout so far ---\n{stdout}\n--- stderr so far ---\n{stderr}",
            started.elapsed(),
        );
    };

    BoundedOutput {
        status_code: status.code(),
        stdout: stdout_handle.join().unwrap_or_default(),
        stderr: stderr_handle.join().unwrap_or_default(),
    }
}

/// [`output_within`] with [`DEFAULT_SANDBOX_TIMEOUT`].
pub fn output_bounded(cmd: Command) -> BoundedOutput {
    output_within(cmd, DEFAULT_SANDBOX_TIMEOUT)
}
