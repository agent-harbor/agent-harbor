// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The audit's worker processes: one session at a time, isolated.
//!
//! Release builds are compiled with `panic = "abort"` (the workspace's
//! `[profile.release]`), so a converter panic ends the whole process and
//! `catch_unwind` cannot contain it. The audit therefore reads sessions in
//! worker processes (`ah session-file audit --worker`): the parent hands each
//! worker one [`AuditJob`] at a time on its stdin, and when a worker dies
//! mid-job, that job is counted as a panic and a fresh worker takes the next
//! one. In builds that unwind (tests, debug), the worker also catches the
//! panic itself and carries on.
//!
//! The protocol is JSON Lines. The parent writes one job per line; the worker
//! answers with [`WorkerMessage`]s: `scanned` once it knows the session's
//! version, any number of `panic`, and exactly one `result`. A worker's panic
//! hook reports only the panic's source location, never its message (a
//! slicing panic quotes the string it sliced, which here is session
//! content), and its stderr goes nowhere. Tracing is off on the threads that
//! read sessions, so a converter's log line cannot carry a record into a log
//! file either. A dying worker leaves no core dump and no Windows Error
//! Reporting dump ([`super::crash_dumps`]); the parent reports how it died
//! (`worker-exited:<class>`, see [`describe_exit`]).

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use ah_agents::session_pollution::{PollutionRoots, TestPollution};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use super::crash_dumps;
use super::discovery::{AuditedSession, PlannedSession};
use super::session_audit::{AuditJob, SessionAudit, SessionOutcome, audit_session, scan_session};
use super::structure::{UNRECORDED_VERSION, identifier};

/// How long past a job's own timeout the parent waits before it kills the
/// worker (the worker enforces the timeout itself; this catches a worker
/// stuck where the timeout cannot reach, such as a tight synchronous loop).
const KILL_GRACE: Duration = Duration::from_secs(60);

/// A line from a worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum WorkerMessage {
    /// The session's structure was read.
    Scanned {
        version: String,
        pollution: Option<TestPollution>,
    },
    /// A panic happened at this source location.
    Panic { location: String },
    /// The job's audit.
    Result(SessionAudit),
}

/// Write one message to stdout as a line.
fn emit(message: &WorkerMessage) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(message).map_err(std::io::Error::other)?;
    line.push(b'\n');
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(&line)?;
    stdout.flush()
}

/// `dir/file.rs:line` of a panic location: enough to find the code, and
/// free of the build machine's paths.
fn short_location(file: &str, line: u32) -> String {
    let parts: Vec<&str> = file.split(['/', '\\']).filter(|part| !part.is_empty()).collect();
    let tail = parts[parts.len().saturating_sub(2)..].join("/");
    format!("{}:{line}", identifier(&tail))
}

/// Report every panic's location on stdout, and nothing else about it.
fn install_panic_reporter() {
    std::panic::set_hook(Box::new(|info| {
        let location = info
            .location()
            .map(|location| short_location(location.file(), location.line()))
            .unwrap_or_else(|| "<unknown>".to_string());
        // Nothing else can be done about a broken pipe here.
        let _ = emit(&WorkerMessage::Panic { location });
        // The location is reported: on Windows, end the process here rather
        // than let a `panic = "abort"` build fail fast into WER.
        crash_dumps::end_panicked_worker();
    }));
}

/// The worker's main loop: read jobs from stdin until it closes.
pub(crate) fn run_worker(scratch_root: Option<PathBuf>) -> Result<()> {
    // Before any job, so before any session is in memory.
    crash_dumps::keep_crashes_from_dumping();
    // Tracing is already off on this thread (`run_on_thread`); converters
    // log as they parse, and their messages may quote records.
    install_panic_reporter();
    let roots = PollutionRoots::for_current_host();
    // Inside the parent's scratch directory when it names one: a worker
    // that dies (a panic in a build that aborts) cannot remove its own,
    // and the parent removes the whole directory when the audit ends.
    let mut builder = tempfile::Builder::new();
    builder.prefix("ah-session-audit-worker-");
    let scratch = match &scratch_root {
        Some(root) => builder.tempdir_in(root),
        None => builder.tempdir(),
    }
    .context("creating the audit's scratch directory")?;
    for line in std::io::stdin().lock().lines() {
        let line = line.context("reading an audit job")?;
        if line.trim().is_empty() {
            continue;
        }
        let job: AuditJob = serde_json::from_str(&line).context("parsing an audit job")?;
        // Again, in case what the last job ran changed the error mode or the
        // exception filter (a library may set its own).
        crash_dumps::keep_crashes_from_dumping();
        let audit = audit_one(&job, &roots, scratch.path());
        emit(&WorkerMessage::Result(audit)).context("writing an audit result")?;
    }
    Ok(())
}

/// Audit one job, containing any panic that unwinds.
fn audit_one(job: &AuditJob, roots: &PollutionRoots, scratch: &Path) -> SessionAudit {
    let panicked = || SessionOutcome::Panicked {
        // The parent fills in the locations the hook reported.
        locations: Vec::new(),
    };
    let scanned = match std::panic::catch_unwind(|| scan_session(job)) {
        Ok(Ok(scanned)) => scanned,
        Ok(Err(class)) => {
            return SessionAudit::ended(
                UNRECORDED_VERSION.to_string(),
                None,
                SessionOutcome::ParseFailed { class },
            );
        }
        Err(_) => return SessionAudit::ended(UNRECORDED_VERSION.to_string(), None, panicked()),
    };
    let version = scanned.version_or_unrecorded();
    let pollution = roots.classify(&scanned.pollution);
    // Best effort: the parent only needs it if this job dies.
    let _ = emit(&WorkerMessage::Scanned {
        version: version.clone(),
        pollution,
    });
    let audited = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .on_thread_start(|| {
                // The blocking pool's threads read files for the converters;
                // keep their tracing off for this runtime's lifetime.
                std::mem::forget(tracing::dispatcher::set_default(&tracing::Dispatch::none()));
            })
            .build()?;
        let audit = runtime.block_on(audit_session(job, &scanned, roots, scratch));
        runtime.shutdown_timeout(Duration::from_secs(5));
        Ok::<_, std::io::Error>(audit)
    }));
    match audited {
        Ok(Ok(audit)) => audit,
        Ok(Err(error)) => SessionAudit::ended(
            version,
            pollution,
            SessionOutcome::ParseFailed {
                class: format!("runtime:{:?}", error.kind()),
            },
        ),
        Err(_) => SessionAudit::ended(version, pollution, panicked()),
    }
}

/// How the parent starts a worker.
#[derive(Debug, Clone)]
pub(crate) struct WorkerCommand {
    pub(crate) program: PathBuf,
    /// The directory workers keep their scratch files in.
    pub(crate) scratch_root: PathBuf,
}

impl WorkerCommand {
    /// This `ah` binary.
    pub(crate) fn current(scratch_root: PathBuf) -> Result<Self> {
        Ok(Self {
            program: std::env::current_exe().context("locating the ah binary for audit workers")?,
            scratch_root,
        })
    }
}

/// A running worker.
struct Worker {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: mpsc::Receiver<String>,
    /// The job object the worker runs in (Windows): dropped after the
    /// worker has been waited for, and kills it if it has not exited.
    #[cfg(windows)]
    _job: Option<ah_sandbox_windows::job_object::JobObjectContainer>,
}

impl Worker {
    fn spawn(command: &WorkerCommand) -> Result<Self> {
        let mut child = Command::new(&command.program)
            .args(["session-file", "audit", "--worker", "--scratch-dir"])
            .arg(&command.scratch_root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // A worker's stderr may carry what a dependency prints; it is
            // never shown.
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("starting audit worker {}", command.program.display()))?;
        #[cfg(windows)]
        let job = crash_dumps::contain_worker(&child);
        let stdout = child.stdout.take().context("audit worker has no stdout")?;
        let stdin = child.stdin.take();
        let (sender, lines) = mpsc::channel();
        std::thread::Builder::new()
            .name("ah-audit-reader".to_string())
            .spawn(move || {
                for line in BufReader::new(stdout).lines() {
                    let Ok(line) = line else { break };
                    if sender.send(line).is_err() {
                        break;
                    }
                }
            })
            .context("starting the audit worker reader thread")?;
        Ok(Self {
            child,
            stdin,
            lines,
            #[cfg(windows)]
            _job: job,
        })
    }

    fn send(&mut self, job: &AuditJob) -> std::io::Result<()> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::BrokenPipe))?;
        let mut line = serde_json::to_vec(job).map_err(std::io::Error::other)?;
        line.push(b'\n');
        stdin.write_all(&line)?;
        stdin.flush()
    }

    /// Stop the worker and describe how it ended.
    fn end(mut self, kill: bool) -> String {
        drop(self.stdin.take());
        if kill {
            let _ = self.child.kill();
        }
        match self.child.wait() {
            Ok(status) => describe_exit(status),
            Err(_) => "unknown".to_string(),
        }
    }
}

/// How a worker ended: `signal-<n>` (Unix), a class of
/// [`crash_dumps::describe_windows_exit`] (Windows), or `code-<n>`.
fn describe_exit(status: std::process::ExitStatus) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt as _;
        if let Some(signal) = status.signal() {
            return format!("signal-{signal}");
        }
    }
    #[cfg(windows)]
    if let Some(code) = status.code() {
        // Windows exit codes are 32-bit unsigned; NTSTATUS values come out
        // of `code()` negative.
        return crash_dumps::describe_windows_exit(code as u32);
    }
    match status.code() {
        Some(code) => format!("code-{code}"),
        None => "unknown".to_string(),
    }
}

/// One parent-side slot: runs jobs through one worker at a time, replacing
/// it when it dies or hangs.
pub(crate) struct WorkerSlot {
    command: WorkerCommand,
    worker: Option<Worker>,
}

impl WorkerSlot {
    pub(crate) fn new(command: WorkerCommand) -> Self {
        Self {
            command,
            worker: None,
        }
    }

    fn worker(&mut self) -> Result<&mut Worker> {
        if self.worker.is_none() {
            self.worker = Some(Worker::spawn(&self.command)?);
        }
        Ok(self.worker.as_mut().expect("worker was just started"))
    }

    /// Audit one planned session. Fails only when no worker can be started.
    pub(crate) fn run(&mut self, planned: &PlannedSession) -> Result<AuditedSession> {
        let audit = self.audit(&planned.job)?;
        Ok(AuditedSession {
            agent: planned.job.agent,
            path: planned.job.path.clone(),
            bytes: planned.bytes,
            lossy: planned.lossy,
            audit,
        })
    }

    fn audit(&mut self, job: &AuditJob) -> Result<SessionAudit> {
        if self.worker()?.send(job).is_err() {
            // The worker died between jobs; a fresh one gets this one.
            if let Some(worker) = self.worker.take() {
                worker.end(true);
            }
            self.worker()?
                .send(job)
                .context("sending a job to a freshly started audit worker")?;
        }
        let deadline = Instant::now() + Duration::from_secs(job.timeout_secs) + KILL_GRACE;
        let mut scanned: Option<(String, Option<TestPollution>)> = None;
        let mut panics: Vec<String> = Vec::new();
        let ended = |scanned: Option<(String, Option<TestPollution>)>, outcome| {
            let (version, pollution) =
                scanned.unwrap_or_else(|| (UNRECORDED_VERSION.to_string(), None));
            SessionAudit::ended(version, pollution, outcome)
        };
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let worker = self.worker.as_mut().expect("a worker is running this job");
            match worker.lines.recv_timeout(remaining) {
                Ok(line) => match serde_json::from_str::<WorkerMessage>(&line) {
                    Ok(WorkerMessage::Scanned { version, pollution }) => {
                        scanned = Some((version, pollution));
                    }
                    Ok(WorkerMessage::Panic { location }) => panics.push(location),
                    Ok(WorkerMessage::Result(audit)) if panics.is_empty() => return Ok(audit),
                    // A panic that unwound (a watcher task's, or the
                    // converter's in a build that unwinds): what the worker
                    // counted after it is not trustworthy.
                    Ok(WorkerMessage::Result(audit)) => {
                        return Ok(SessionAudit::ended(
                            audit.version,
                            audit.pollution,
                            SessionOutcome::Panicked { locations: panics },
                        ));
                    }
                    // Not a protocol line: something the binary printed.
                    Err(_) => {}
                },
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if let Some(worker) = self.worker.take() {
                        worker.end(true);
                    }
                    return Ok(ended(scanned, SessionOutcome::TimedOut));
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    // The worker died mid-job: a panic in a build that
                    // aborts, or a crash.
                    let exit = self.worker.take().map(|worker| worker.end(false));
                    let locations = if panics.is_empty() {
                        vec![format!("worker-exited:{}", exit.unwrap_or_default())]
                    } else {
                        panics
                    };
                    return Ok(ended(scanned, SessionOutcome::Panicked { locations }));
                }
            }
        }
    }
}

impl Drop for WorkerSlot {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            // Closing stdin ends the worker's loop.
            worker.end(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn panic_locations_keep_only_the_last_two_components() {
        assert_eq!(
            short_location(
                "/build/source/crates/ah-agents/src/session_watchers/codex.rs",
                42
            ),
            "session_watchers/codex.rs:42"
        );
        assert_eq!(short_location("C:\\src\\lib.rs", 7), "src/lib.rs:7");
        assert_eq!(short_location("main.rs", 1), "main.rs:1");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn worker_messages_round_trip_as_tagged_json_lines() {
        let message = WorkerMessage::Panic {
            location: "a/b.rs:1".into(),
        };
        let line = serde_json::to_string(&message).expect("serialize");
        assert_eq!(line, r#"{"panic":{"location":"a/b.rs:1"}}"#);
        assert_eq!(
            serde_json::from_str::<WorkerMessage>(&line).expect("deserialize"),
            message
        );
    }
}
