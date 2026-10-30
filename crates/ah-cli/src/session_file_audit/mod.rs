// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah session-file audit`: the import's dry run over the real native
//! stores of this machine, without moving their content
//! (`specs/Fleet-Session-Archive.md` §6).
//!
//! The audit finds every native session ([`discovery`]) and runs, in an
//! isolated worker process per session ([`worker`]), the import's phases
//! ([`session_audit::audit_session`]): parse, provenance, AHR conversion and
//! index-text extraction ([`phases`]). It reports aggregates per agent and
//! agent version, the failures of each phase, and the structural signature
//! of each failure class ([`report`]); records are described by
//! [`structure`] only. Agent Harbor's own test sessions in the real stores
//! (`ah_agents::session_pollution`) are counted apart. The other exclusion
//! of §3, sessions Agent Harbor itself recorded, is applied by the upload
//! (`crate::session_import_upload`), not by the audit.

mod crash_dumps;
pub(crate) mod discovery;
mod phases;
mod report;
pub(crate) mod session_audit;
mod structure;
mod worker;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};
use std::time::SystemTime;

use ah_agents::session_pollution::PollutionRoots;
use anyhow::{Context, Result, bail};
use clap::{Args, ValueEnum};

use self::discovery::{AuditedSession, StoreLocations};
use self::report::{ReportContext, build_report, format_report};
use self::worker::{WorkerCommand, WorkerSlot};
use crate::rest_cli::{print_json, write_stdout};
use crate::session_file_cmd::SessionFileAgent;

/// Default number of sessions read at once. Reading is mostly waiting for a
/// converter to go idle, so a few workers keep a host busy without
/// starving the agents running on it.
const DEFAULT_JOBS: usize = 4;

/// Default per-session limit for reading and converting.
const DEFAULT_FILE_TIMEOUT_SECS: u64 = 600;

#[derive(Debug, Clone, Args)]
pub struct SessionFileAuditArgs {
    /// Audit only these agent formats (comma-separated or repeated). Default:
    /// every format `ah session-file` reads.
    #[arg(long = "agents", value_enum, value_delimiter = ',')]
    pub agents: Vec<SessionFileAgent>,
    /// Read the stores under this directory, laid out as a home directory
    /// (`<root>/.claude/projects`, `<root>/.codex/sessions`, …), instead of
    /// this user's. Variables that relocate a store (`CLAUDE_CONFIG_DIR`,
    /// `CODEX_HOME`, `COPILOT_HOME`, `GEMINI_DIR`) are then ignored.
    #[arg(long = "root", value_name = "DIR")]
    pub root: Option<PathBuf>,
    /// Sessions read at once, each in its own worker process.
    #[arg(long = "jobs", value_name = "N", default_value_t = DEFAULT_JOBS)]
    pub jobs: usize,
    /// Give up on a session whose read and conversion take longer than this;
    /// it is counted as a timeout.
    #[arg(long = "file-timeout-secs", value_name = "SECS", default_value_t = DEFAULT_FILE_TIMEOUT_SECS)]
    pub file_timeout_secs: u64,
    /// Internal: serve audit jobs on stdin as a worker process.
    #[arg(long = "worker", hide = true)]
    pub worker: bool,
    /// Internal: the directory a worker keeps its scratch files in.
    #[arg(long = "scratch-dir", hide = true, requires = "worker")]
    pub scratch_dir: Option<PathBuf>,
}

impl SessionFileAuditArgs {
    pub async fn run(self, json: bool) -> Result<()> {
        if self.worker {
            let scratch_dir = self.scratch_dir.clone();
            return run_on_thread("ah-audit-worker", move || worker::run_worker(scratch_dir)).await;
        }
        // The parent reads stores too: discovery lists the sessions of
        // multi-session stores (OpenCode, Goose, Cursor, AntiGravity, Zed)
        // and reads their rows' working directories and versions, and SQLite
        // keeps the pages it read in memory. A crash here would dump that as surely as a
        // worker's, so the parent takes the workers' guards, before any
        // store is opened. They stay until the process exits rather than
        // being undone when the audit returns: freed memory still holds
        // what was read, and on Unix a zero hard `RLIMIT_CORE` cannot be
        // raised again anyway. Errors are still reported as usual (the
        // guards only keep the operating system from writing a crash dump
        // or a crash report).
        crash_dumps::keep_crashes_from_dumping();
        if self.jobs == 0 {
            bail!("--jobs must be at least 1");
        }
        if self.file_timeout_secs == 0 {
            bail!("--file-timeout-secs must be at least 1");
        }
        let locations = match &self.root {
            Some(root) => {
                if !root.is_dir() {
                    bail!("--root {} is not a directory", root.display());
                }
                StoreLocations {
                    home: root.clone(),
                    honor_environment: false,
                }
            }
            None => StoreLocations {
                home: dirs::home_dir().context("cannot determine the home directory")?,
                honor_environment: true,
            },
        };
        let agents = if self.agents.is_empty() {
            SessionFileAgent::value_variants().to_vec()
        } else {
            let mut agents = self.agents.clone();
            agents.sort();
            agents.dedup();
            agents
        };
        // The workers' scratch files live here, so that the files of a
        // worker that dies are removed too.
        let scratch = tempfile::Builder::new()
            .prefix("ah-session-audit-")
            .tempdir()
            .context("creating the audit's scratch directory")?;
        let options = AuditOptions {
            agents,
            locations,
            jobs: self.jobs,
            file_timeout_secs: self.file_timeout_secs,
            worker: WorkerCommand::current(scratch.path().to_path_buf())?,
        };
        let report = run_on_thread("ah-audit", move || run_audit(&options)).await?;
        // Removes what any worker that died left behind.
        drop(scratch);
        if json {
            print_json(&report)
        } else {
            write_stdout(format_report(&report))
        }
    }
}

/// Run `work` on a thread of its own and await it. The audit drives
/// processes and blocking reads, and a worker builds its own runtime per
/// session, which it cannot do on a thread that already runs one.
async fn run_on_thread<T: Send + 'static>(
    name: &str,
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name(name.to_string())
        .spawn(move || {
            // No logging on this thread: what the code below logs (a store
            // it opens, a record it rejects) names session files, whose
            // directories are named after working directories, and may quote
            // records. The report is the only output.
            let _no_tracing = tracing::dispatcher::set_default(&tracing::Dispatch::none());
            // The receiver only goes away if the command was cancelled.
            let _ = sender.send(work());
        })
        .with_context(|| format!("starting thread {name}"))?;
    receiver.await.context("the audit thread ended without a result")?
}

/// What [`run_audit`] audits and how.
pub(crate) struct AuditOptions {
    pub(crate) agents: Vec<SessionFileAgent>,
    pub(crate) locations: StoreLocations,
    pub(crate) jobs: usize,
    pub(crate) file_timeout_secs: u64,
    pub(crate) worker: WorkerCommand,
}

/// Discover, audit and aggregate.
pub(crate) fn run_audit(options: &AuditOptions) -> Result<report::AuditReport> {
    let roots = PollutionRoots::for_current_host();
    let plan = discovery::plan(
        &options.agents,
        &options.locations,
        &discovery::PlanContext {
            timeout_secs: options.file_timeout_secs,
            now: SystemTime::now(),
            roots: &roots,
            excluded_roots: &[],
        },
    );
    let mut sessions: Vec<AuditedSession> = plan.settled.clone();
    sessions.extend(run_jobs(plan.jobs.clone(), options)?);
    Ok(build_report(
        ReportContext {
            host: gethostname::gethostname().to_string_lossy().trim().to_string(),
            generated_at: chrono::Utc::now(),
            agents: options.agents.clone(),
        },
        &plan,
        &sessions,
    ))
}

/// Audit `jobs` on `options.jobs` worker slots.
fn run_jobs(
    jobs: Vec<discovery::PlannedSession>,
    options: &AuditOptions,
) -> Result<Vec<AuditedSession>> {
    let total = jobs.len();
    let queue = Arc::new(Mutex::new(VecDeque::from(jobs)));
    let (sender, receiver) = mpsc::channel::<Result<AuditedSession>>();
    let mut handles = Vec::new();
    for slot_index in 0..options.jobs.min(total.max(1)) {
        let queue = Arc::clone(&queue);
        let sender = sender.clone();
        let command = options.worker.clone();
        let handle = std::thread::Builder::new()
            .name(format!("ah-audit-slot-{slot_index}"))
            .spawn(move || {
                let mut slot = WorkerSlot::new(command);
                loop {
                    // A poisoned queue means another slot panicked while
                    // holding it; the queue itself is intact.
                    let next =
                        queue.lock().unwrap_or_else(|poison| poison.into_inner()).pop_front();
                    let Some(planned) = next else { break };
                    let result = slot.run(&planned);
                    let stop = result.is_err();
                    if sender.send(result).is_err() || stop {
                        break;
                    }
                }
            })
            .context("starting an audit slot thread")?;
        handles.push(handle);
    }
    drop(sender);
    let mut sessions = Vec::with_capacity(total);
    let mut first_error = None;
    for result in receiver {
        match result {
            Ok(session) => sessions.push(session),
            Err(error) => {
                first_error.get_or_insert(error);
            }
        }
    }
    for handle in handles {
        let _ = handle.join();
    }
    if let Some(error) = first_error {
        return Err(error);
    }
    Ok(sessions)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The parent `ah session-file audit` takes the workers' guards against
    /// crash dumps before it reads anything (FSA2w): discovery opens SQLite
    /// stores, whose rows a dump of the parent would hold. Driven through
    /// [`SessionFileAuditArgs::run`] itself, with arguments it rejects right
    /// after the guards are set, so the test also shows that the parent's
    /// ordinary error reporting is unchanged: the error comes back with its
    /// message. On Windows the guards are taken away first, so the read-back
    /// shows that `run` set them (on Unix a zero hard core limit cannot be
    /// raised again, so the test only reads it). Each test runs in its own
    /// process (nextest), so changing this process's crash handling is
    /// contained.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn audit_parent_keeps_crash_dumps_away_and_still_reports_errors() {
        #[cfg(windows)]
        {
            crash_dumps::drop_in_process_guards();
            assert!(
                !crash_dumps::guards_in_place(),
                "the guards were taken away before the run"
            );
        }
        let args = SessionFileAuditArgs {
            agents: Vec::new(),
            root: None,
            jobs: 0,
            file_timeout_secs: DEFAULT_FILE_TIMEOUT_SECS,
            worker: false,
            scratch_dir: None,
        };
        let error = args.run(true).await.expect_err("--jobs 0 is rejected");
        assert_eq!(error.to_string(), "--jobs must be at least 1");
        assert!(
            crash_dumps::guards_in_place(),
            "the audit parent left crash dumps possible"
        );
    }
}
