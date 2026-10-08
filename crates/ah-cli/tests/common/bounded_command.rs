// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Deadline-bounded `Command::output()` for tests that drive `ah sandbox`.
//!
//! # Why
//!
//! `std::process::Command::output()` waits for the child **forever**. That is
//! fine when the child always terminates, but `ah sandbox` talks to a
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
//!
//! # Live output
//!
//! The bound above fires only when it is shorter than the time the test runner
//! gives the whole test, and it is not always: [`DEFAULT_SANDBOX_TIMEOUT`] is
//! 600 s, while nextest gives each test of `sandbox_workspace_agentharborfs_windows`
//! 360 s in all (`.config/nextest.toml`) for a host run and two sandboxed runs.
//! When nextest's deadline comes first it kills the test process, and whatever
//! the test meant to write about a run *after* the run returned — the capture
//! logs those tests write — is never written. Measured: the timeouts of
//! `e2e_windows_sandbox_a_removed_workspace_object_stays_removed` and
//! `e2e_windows_sandbox_a_name_taken_from_the_workspace_is_a_new_object` on
//! 2026-10-07 and 2026-10-08 left a capture of each run that had finished and
//! nothing of the one in flight, and the last finished run's capture was then
//! read as the place the test had hung (agent-harbor-pm
//! `issues/2026-10-08-a-bash-child-that-inherits-a-workspace-directory-handle-hangs-at-startup.md`).
//!
//! So each drain thread also appends what it reads, as it reads it, to a file
//! of its own (`<stem>.stdout.log`, `<stem>.stderr.log`), and the run names the
//! files on the test's stderr before the child starts. A test killed mid-run
//! leaves them behind with everything the child had printed — the AgentHarborFS
//! shim's per-hook log carries a timestamp per line, so they show whether the
//! child was still making progress and where it stopped — and the runner prints
//! their names with the killed test's output. A run that completes removes them:
//! its output is in the returned [`BoundedOutput`], which the caller keeps as it
//! sees fit. A run this module times out keeps them and names them in its panic.

#![allow(dead_code)] // Each test binary uses the subset it needs.

use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use wait_timeout::ChildExt;

/// Default bound for one `ah sandbox` invocation in these tests.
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

/// The files a run's output is streamed to while it runs (module docs, "Live
/// output").
pub struct LiveOutput {
    pub stdout: PathBuf,
    pub stderr: PathBuf,
}

impl LiveOutput {
    /// The live files for the stem `stem`: `<stem>.stdout.log` and
    /// `<stem>.stderr.log`.
    pub fn at(stem: &Path) -> Self {
        let with = |suffix: &str| {
            let mut name = stem.as_os_str().to_owned();
            name.push(suffix);
            PathBuf::from(name)
        };
        Self {
            stdout: with(".stdout.log"),
            stderr: with(".stderr.log"),
        }
    }

    /// A fresh pair in the temp directory, unique to this process and run.
    fn fresh() -> Self {
        static RUNS: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        Self::at(&std::env::temp_dir().join(format!(
            "ah-bounded-run-{}-{}-{nanos}",
            std::process::id(),
            RUNS.fetch_add(1, Ordering::Relaxed)
        )))
    }

    fn remove(&self) {
        let _ = std::fs::remove_file(&self.stdout);
        let _ = std::fs::remove_file(&self.stderr);
    }
}

/// Run `cmd` to completion, panicking with a diagnostic if it outlives
/// `timeout` instead of hanging the test until nextest kills it.
///
/// The child is killed (and reaped) before panicking so a timed-out case
/// cannot leave an `ah.exe` behind to interfere with the rest of the run.
/// While it runs, its output is streamed to a fresh pair of live files
/// (module docs, "Live output").
pub fn output_within(cmd: Command, timeout: Duration) -> BoundedOutput {
    output_within_live(cmd, timeout, &LiveOutput::fresh())
}

/// [`output_within`], streaming the child's output to `live` while it runs.
pub fn output_within_live(mut cmd: Command, timeout: Duration, live: &LiveOutput) -> BoundedOutput {
    let rendered = format!("{cmd:?}");
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let open_live = |path: &Path| {
        File::create(path)
            .unwrap_or_else(|e| panic!("create the live output file {}: {e}", path.display()))
    };
    let (stdout_live, stderr_live) = (open_live(&live.stdout), open_live(&live.stderr));
    // Named before the child starts, so a test killed while it runs has
    // already said where its output is. The command is cut short: a sandboxed
    // script can be pages long, and its first words say which run this is.
    let _ = writeln!(
        std::io::stderr(),
        "[bounded-run] {}\n  live output: {}\n               {}",
        rendered.chars().take(240).collect::<String>(),
        live.stdout.display(),
        live.stderr.display()
    );
    let mut child = cmd.spawn().unwrap_or_else(|e| panic!("spawn {rendered}: {e}"));

    // Drain both pipes concurrently; see the module docs on why waiting
    // without draining is a deadlock. Each chunk also goes to the live file as
    // it arrives: an unbuffered `File`, so it is the file system's the moment
    // the write returns and survives this process being killed.
    fn drain<R: Read + Send + 'static>(
        pipe: Option<R>,
        mut live: File,
    ) -> std::thread::JoinHandle<String> {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut pipe) = pipe {
                let mut chunk = [0u8; 8192];
                loop {
                    match pipe.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(n) => {
                            buf.extend_from_slice(&chunk[..n]);
                            // A failed write costs the live copy, never the
                            // captured output.
                            let _ = live.write_all(&chunk[..n]);
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(_) => break,
                    }
                }
            }
            String::from_utf8_lossy(&buf).into_owned()
        })
    }
    let stdout_handle = drain(child.stdout.take(), stdout_live);
    let stderr_handle = drain(child.stderr.take(), stderr_live);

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
             live output (kept): {} and {}\n\
             --- stdout so far ---\n{stdout}\n--- stderr so far ---\n{stderr}",
            started.elapsed(),
            live.stdout.display(),
            live.stderr.display(),
        );
    };

    let output = BoundedOutput {
        status_code: status.code(),
        stdout: stdout_handle.join().unwrap_or_default(),
        stderr: stderr_handle.join().unwrap_or_default(),
    };
    live.remove();
    output
}

/// [`output_within`] with [`DEFAULT_SANDBOX_TIMEOUT`].
pub fn output_bounded(cmd: Command) -> BoundedOutput {
    output_within(cmd, DEFAULT_SANDBOX_TIMEOUT)
}

#[cfg(test)]
mod live_output_tests {
    //! The live output of a bounded run (module docs, "Live output"). Each
    //! child here is ONE process that prints at once and then waits — `ping`
    //! on Windows, `sh` replaced by `sleep` elsewhere — so a kill reaches
    //! everything holding its pipes.

    use super::*;

    /// A child that prints `marker()` at once and then waits about
    /// `seconds` seconds.
    fn print_then_wait(seconds: u32) -> Command {
        if cfg!(windows) {
            // `ping` prints its "Pinging 127.0.0.1 …" header before the first
            // echo and then one line a second, `-n` echoes in all.
            let mut cmd = Command::new("ping");
            cmd.args(["-n", &(seconds + 1).to_string(), "127.0.0.1"]);
            cmd
        } else {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", &format!("echo 127.0.0.1; exec sleep {seconds}")]);
            cmd
        }
    }

    fn marker() -> &'static str {
        "127.0.0.1"
    }

    fn live_in(dir: &tempfile::TempDir) -> LiveOutput {
        LiveOutput::at(&dir.path().join("run"))
    }

    fn read(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap_or_default()
    }

    /// What a child has printed is on disk while it still runs — what is
    /// left of a run when the test runner kills the test in the middle of
    /// it — and a run that completes leaves no file behind. Without the
    /// live copy the output exists only in this process's memory until the
    /// child exits, and the marker is never found while it runs.
    #[test]
    fn a_runs_output_is_on_disk_while_it_runs_and_gone_when_it_completes() {
        let dir = tempfile::tempdir().expect("temp dir");
        let live = live_in(&dir);
        let (stdout_path, stderr_path) = (live.stdout.clone(), live.stderr.clone());
        let run = std::thread::spawn(move || {
            output_within_live(print_then_wait(5), Duration::from_secs(120), &live)
        });
        // Bounded by the run itself: it ends when the child does.
        let mut seen_while_running = false;
        while !run.is_finished() {
            if read(&stdout_path).contains(marker()) {
                seen_while_running = !run.is_finished();
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let output = run.join().expect("the run completes");
        assert!(
            seen_while_running,
            "the child's output was not in {} while it ran (it printed: {:?})",
            stdout_path.display(),
            output.stdout
        );
        assert!(
            output.stdout.contains(marker()),
            "captured: {:?}",
            output.stdout
        );
        assert!(
            !stdout_path.exists() && !stderr_path.exists(),
            "a completed run left its live files behind"
        );
    }

    /// A run this module times out keeps its live files and names them.
    #[test]
    fn a_run_that_times_out_keeps_its_live_output_and_names_it() {
        let dir = tempfile::tempdir().expect("temp dir");
        let live = live_in(&dir);
        let (stdout_path, stderr_path) = (live.stdout.clone(), live.stderr.clone());
        let Err(panic) = std::panic::catch_unwind(move || {
            output_within_live(print_then_wait(60), Duration::from_secs(5), &live)
        }) else {
            panic!("a 60-second child returned within a 5-second bound");
        };
        let message = panic
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| panic.downcast_ref::<&str>().map(|s| (*s).to_string()))
            .unwrap_or_default();
        assert!(
            message.contains(&stdout_path.display().to_string())
                && message.contains(&stderr_path.display().to_string()),
            "the panic does not name the live files: {message}"
        );
        assert!(
            read(&stdout_path).contains(marker()),
            "the kept live file lacks what the child printed: {:?}",
            read(&stdout_path)
        );
        assert!(stderr_path.exists(), "the stderr live file was not kept");
    }
}
