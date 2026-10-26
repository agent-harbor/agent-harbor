// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A review run's identity — its session, its reviewers' rows, its report and
//! its `session.finished` — kept by the process that dispatched it.
//!
//! `ah review changes|codebase` is an ah-lib loop (`review-fan-out.ts`) running
//! as a workflow task on the daemon, and every reviewer is a session the daemon
//! launched. What the loop cannot be is the run's *registrar*: the run must
//! have an id that resolves before the loop starts (a detached launch prints
//! it), its parent row must not go terminal over a child still claiming to run,
//! and a loop that crashes must still leave a settled run behind — none of which
//! a script that might not finish can promise. So the dispatcher registers the
//! run before handing it over ([`ReviewRun::begin`]), follows it while it runs,
//! and settles it when the loop exits ([`ReviewRun::settle_from`]), from the
//! events the loop appends to a file in a directory only the two of them can
//! reach ([`RunChannel`]).
//!
//! Nothing here launches an agent, prepares a workspace or merges anything:
//! those go through the SDK and the public `ah review merge`/`cleanup`
//! commands (`crates/ah-cli/tests/review_is_a_workflow.rs` guards it).

use std::collections::BTreeMap;
use std::io::{BufRead as _, Seek as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ah_domain_types::AgentSoftware;
use ah_notification_routing::{FanOutParent, FinishedRun, RunStep, TerminalOutcome};
use anyhow::Context as _;
use serde::Deserialize;

use super::invocation::review_artifact_coordinate_paths;
use super::record::{
    ReviewDisposition, ReviewNudgeAttempt, ReviewPhase, ReviewPhaseState, ReviewRunProgress,
};
use crate::run_sessions::RunSessions;
use crate::session_progress::{ProgressChannel, slow_poll_interval};
use crate::session_report::{
    ReportProgress, finish_report_with_progress, load_report, record_report_progress, reports_dir,
    start_report,
};

/// The private directory a run's dispatcher and its loop share: the run plan the
/// loop reads once, and the event file it appends to.
///
/// Created owner-only under the system temporary directory, never under the run
/// directory: reviewers can write the run directory (an in-place reviewer works
/// in the very checkout it lives in), and the events are what the run's verdict
/// is settled from. Removed when the dispatcher is done with it.
pub(crate) struct RunChannel {
    dir: tempfile::TempDir,
}

impl RunChannel {
    /// Create the directory.
    pub(crate) fn new() -> anyhow::Result<Self> {
        let dir = tempfile::Builder::new()
            .prefix("ah-review-run-")
            .tempdir()
            .context("create the review run's private directory")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))
                .context("restrict the review run's private directory")?;
        }
        Ok(Self { dir })
    }

    /// The run plan's path.
    pub(crate) fn plan_file(&self) -> PathBuf {
        self.dir.path().join("plan.json")
    }

    /// The event file's path.
    pub(crate) fn events_file(&self) -> PathBuf {
        self.dir.path().join("events.jsonl")
    }
}

/// One line of the event file, as the loop writes it
/// (`ah-lib/loops/review-fan-out.ts`, `RunEvents`).
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "event", rename_all = "kebab-case")]
pub(crate) enum RunEvent {
    /// The live phase and the retry counts.
    Progress {
        #[serde(default)]
        phases: BTreeMap<String, String>,
        #[serde(default)]
        attempts: Vec<AttemptEvent>,
    },
    /// A reviewer started, ended its work, or finished with an outcome.
    Reviewer {
        reviewer: String,
        state: String,
        #[serde(default)]
        outcome: Option<String>,
        #[serde(default)]
        workspace: Option<PathBuf>,
        #[serde(default, rename = "consoleLog")]
        console_log: Option<PathBuf>,
    },
    /// A prepared run's account of itself, after its teardown.
    Finished(FinishedEvent),
    /// A run that ends without a teardown of its own (in place, or one that
    /// failed before it allocated anything).
    Settled {
        failed: bool,
        #[serde(default)]
        failure: Option<String>,
        #[serde(default)]
        attempts: Vec<AttemptEvent>,
    },
}

/// One reviewer's schema-gate spend, as the loop counts it.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AttemptEvent {
    child: String,
    attempts: usize,
    nudges_sent: usize,
    budget: usize,
}

impl AttemptEvent {
    fn to_report(&self) -> crate::session_report::ReportAttempts {
        ReviewNudgeAttempt {
            child: self.child.clone(),
            attempts: self.attempts,
            nudges_sent: self.nudges_sent,
            budget: self.budget,
        }
        .to_report()
    }
}

/// One reviewer's verdict, from structured facts the loop read.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct VerdictEvent {
    id: String,
    outcome: String,
    #[serde(default)]
    narrative: Option<String>,
}

/// A prepared run's account of itself.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FinishedEvent {
    reviewers: Vec<String>,
    #[serde(default)]
    workspaces: BTreeMap<String, PathBuf>,
    verdicts: Vec<VerdictEvent>,
    #[serde(default)]
    failure: Option<String>,
    phases: BTreeMap<String, String>,
    #[serde(default)]
    unexplained_reviewer_failure: bool,
    children_released: bool,
    #[serde(default)]
    keep: bool,
    #[serde(default)]
    attempts: Vec<AttemptEvent>,
    #[serde(default)]
    loop_resolution: Option<String>,
}

fn outcome_from(text: &str) -> anyhow::Result<TerminalOutcome> {
    Ok(match text {
        "succeeded" => TerminalOutcome::Succeeded,
        "failed" => TerminalOutcome::Failed,
        "cancelled" => TerminalOutcome::Cancelled,
        other => anyhow::bail!("unknown outcome {other:?}"),
    })
}

/// The run's phases as the loop resolved them: each `pending`, `succeeded` or
/// `failed`. A phase the loop does not mention is pending, so a loop that
/// forgot a phase reads as a run that is not finished, never as one that is.
pub(crate) fn progress_from(
    phases: &BTreeMap<String, String>,
) -> anyhow::Result<ReviewRunProgress> {
    let mut progress = ReviewRunProgress::new();
    for (name, state) in phases {
        let phase = ReviewPhase::all()
            .into_iter()
            .find(|phase| phase.as_str() == name)
            .with_context(|| format!("unknown review phase {name:?}"))?;
        if phase == ReviewPhase::Disposition {
            // Resolved through the disposition, never directly.
            continue;
        }
        let state = match state.as_str() {
            "pending" => ReviewPhaseState::Pending,
            "succeeded" => ReviewPhaseState::Succeeded,
            "failed" => ReviewPhaseState::Failed,
            other => anyhow::bail!("unknown state {other:?} for review phase {name}"),
        };
        progress.resolve(phase, state);
    }
    Ok(progress)
}

/// A registered review run.
pub(crate) struct ReviewRun {
    pub(crate) run_dir: PathBuf,
    pub(crate) run_id: String,
    pub(crate) reviewers: Vec<String>,
    pub(crate) sessions: Option<RunSessions>,
    agent: AgentSoftware,
    loop_mode: String,
    started: Instant,
}

impl ReviewRun {
    /// Register the run: its parent session (whose id is the run id) and a
    /// child row per reviewer, before any execution shape is chosen — so
    /// `ah session report|show <run-id>` resolve from this moment and no shape
    /// can omit the children — and its report, with the reviewers it is about
    /// to launch.
    pub(crate) async fn begin(
        run_dir: &Path,
        summary: &str,
        repo_root: &Path,
        agent: AgentSoftware,
        reviewers: &[String],
        loop_mode: &str,
    ) -> Self {
        let run_id = super::invocation::review_run_id(run_dir).to_string();
        let sessions = RunSessions::open(&run_id).await;
        if let Some(sessions) = sessions.as_ref() {
            sessions.register_run(summary, repo_root, agent, reviewers).await;
            sessions.register_reviewers(reviewers, repo_root, agent).await;
        }
        let run = Self {
            run_dir: run_dir.to_path_buf(),
            run_id,
            reviewers: reviewers.to_vec(),
            sessions,
            agent,
            loop_mode: loop_mode.to_string(),
            started: Instant::now(),
        };
        run.start_report(&BTreeMap::new());
        run.record_progress(&ReviewRunProgress::new(), &[]);
        run
    }

    /// The id of the row a reviewer's daemon sessions are recorded under.
    pub(crate) fn reviewer_session_id(&self, reviewer: &str) -> String {
        crate::run_sessions::reviewer_child_session_id(&self.run_id, reviewer)
    }

    fn start_report(&self, workspaces: &BTreeMap<String, PathBuf>) {
        if let Err(error) = reports_dir().and_then(|dir| {
            start_report(
                &dir,
                &self.run_id,
                "review",
                "reviewers",
                &self.reviewers,
                workspaces,
                &review_artifact_coordinate_paths(&self.run_dir),
            )
            .map(|_| ())
        }) {
            // Never fatal: a run that cannot write its report must still run.
            tracing::warn!("could not start the run's session report: {error:#}");
        }
    }

    fn record_progress(
        &self,
        progress: &ReviewRunProgress,
        attempts: &[crate::session_report::ReportAttempts],
    ) {
        if let Err(error) = reports_dir().and_then(|dir| {
            record_report_progress(
                &dir,
                &self.run_id,
                &ReportProgress {
                    phase: progress.phase_name(),
                    disposition: progress.disposition().map(ReviewDisposition::as_str),
                    attempts,
                    failure: None,
                    conclusion: None,
                    ..ReportProgress::default()
                },
            )
            .map(|_| ())
        }) {
            tracing::debug!("could not record the run's phase on its report: {error:#}");
        }
    }

    /// Apply one live event: the phase and retry counts on the report, a
    /// reviewer's row as its work ends.
    async fn apply_live(&self, event: &RunEvent, workspaces: &mut BTreeMap<String, PathBuf>) {
        match event {
            RunEvent::Progress { phases, attempts } => {
                if phases.is_empty() {
                    // Retry counts only: keep the phase the report already has.
                    let attempts: Vec<_> = attempts.iter().map(AttemptEvent::to_report).collect();
                    if let Ok(dir) = reports_dir() {
                        let phase = load_report(&dir, &self.run_id).ok().and_then(|r| r.phase);
                        let _ = record_report_progress(
                            &dir,
                            &self.run_id,
                            &ReportProgress {
                                phase: phase.as_deref(),
                                disposition: None,
                                attempts: &attempts,
                                failure: None,
                                conclusion: None,
                                ..ReportProgress::default()
                            },
                        );
                    }
                    return;
                }
                match progress_from(phases) {
                    Ok(progress) => {
                        let attempts: Vec<_> =
                            attempts.iter().map(AttemptEvent::to_report).collect();
                        self.record_progress(&progress, &attempts);
                    }
                    Err(error) => tracing::warn!("ignored a malformed run event: {error:#}"),
                }
            }
            RunEvent::Reviewer {
                reviewer,
                state,
                outcome,
                workspace,
                console_log,
            } => {
                let Some(sessions) = self.sessions.as_ref() else {
                    return;
                };
                match state.as_str() {
                    "running" => {
                        if let Some(workspace) = workspace {
                            workspaces.insert(reviewer.clone(), workspace.clone());
                            // Re-registered with the workspace it really runs
                            // in, so a reader that asks while it runs sees it.
                            sessions
                                .register_reviewer(
                                    reviewer,
                                    workspace,
                                    console_log.as_deref(),
                                    self.agent,
                                )
                                .await;
                            self.start_report(workspaces);
                        }
                    }
                    "work-ended" => sessions.reviewer_work_ended(reviewer).await,
                    "finished" => match outcome.as_deref().map(outcome_from) {
                        Some(Ok(outcome)) => sessions.finish_reviewer(reviewer, outcome).await,
                        _ => tracing::warn!("a finished reviewer event named no outcome"),
                    },
                    other => tracing::warn!("ignored an unknown reviewer state {other:?}"),
                }
            }
            RunEvent::Finished(_) | RunEvent::Settled { .. } => {}
        }
    }

    /// Follow the loop's event file until `done` resolves, applying each event
    /// as it arrives and publishing `session.slow` once the threshold passes.
    /// Returns every event read, for [`Self::settle_from`].
    pub(crate) async fn follow(
        &self,
        events_file: &Path,
        slow_threshold: Duration,
        done: tokio::sync::oneshot::Receiver<()>,
    ) -> Vec<RunEvent> {
        let mut done = done;
        let mut events = Vec::new();
        let mut offset = 0u64;
        let mut partial = String::new();
        let mut workspaces = BTreeMap::new();
        let poll = Duration::from_millis(200).min(slow_poll_interval(slow_threshold));
        let mut last_slow = None::<Instant>;
        loop {
            let finished = !matches!(
                done.try_recv(),
                Err(tokio::sync::oneshot::error::TryRecvError::Empty)
            );
            for event in read_new_events(events_file, &mut offset, &mut partial) {
                self.apply_live(&event, &mut workspaces).await;
                events.push(event);
            }
            if finished {
                break;
            }
            let elapsed = self.started.elapsed();
            if elapsed >= slow_threshold
                && last_slow.is_none_or(|at| at.elapsed() >= slow_poll_interval(slow_threshold))
            {
                last_slow = Some(Instant::now());
                if let Some(channel) =
                    ProgressChannel::attach(self.sessions.as_ref().map(RunSessions::run_id)).await
                {
                    channel.note_slow("review", &self.run_id, elapsed, slow_threshold).await;
                }
            }
            tokio::time::sleep(poll).await;
        }
        events
    }

    /// Settle the run from the last `finished` or `settled` event the loop
    /// wrote — or, when it wrote neither, as a failed run, because a loop that
    /// exited without saying how the run ended did not finish it.
    pub(crate) async fn settle_from(&self, events: &[RunEvent]) {
        let last = events
            .iter()
            .rev()
            .find(|event| matches!(event, RunEvent::Finished(_) | RunEvent::Settled { .. }));
        match last {
            Some(RunEvent::Finished(finished)) => self.finish(finished).await,
            Some(RunEvent::Settled {
                failed,
                failure,
                attempts,
            }) => self.settle(*failed, failure.as_deref(), attempts, events).await,
            _ => {
                self.settle(
                    true,
                    Some("review loop ended without a terminal event"),
                    &[],
                    events,
                )
                .await
            }
        }
        // Written before the loop was handed the run; removed once the run has
        // finished with its resources, so a later `ah review cleanup` sees a
        // finished run rather than waiting on a process that has gone.
        crate::detach::remove_owner_marker(&self.run_dir);
    }

    /// The run's terminal state, written everywhere a caller reads it.
    ///
    /// Children before parents on both axes (`specs/Task-Resource-Management.md`
    /// §6): each reviewer's row carries its outcome only if its resources were
    /// released, then the report is finished — after the teardown, so a
    /// finished report always carries the run's resource disposition — then one
    /// `session.finished` is published, then the parent's row is written, left
    /// non-terminal when a child's workspace is still held or a phase is still
    /// pending. The outcome is the conjunction of the reviewers' verdicts and of
    /// every phase the loop resolved, so a run whose reviewers all passed and
    /// whose merge did not cannot report success.
    async fn finish(&self, input: &FinishedEvent) {
        let sessions = self.sessions.as_ref();
        if let Some(sessions) = sessions {
            sessions.remember_reviewers(&input.reviewers);
        }
        let mut fan_out = FanOutParent::new(&self.run_id, "review", "reviewers");
        for reviewer in &input.reviewers {
            fan_out.child_started(reviewer);
        }
        for verdict in &input.verdicts {
            match outcome_from(&verdict.outcome) {
                Ok(outcome) => {
                    fan_out.child_finished(verdict.id.clone(), outcome, verdict.narrative.clone())
                }
                Err(error) => tracing::warn!("ignored a malformed verdict: {error:#}"),
            }
        }
        let reaping = fan_out.release_children(|child| {
            if input.children_released {
                Ok(())
            } else {
                Err(format!("{child}'s workspace could not be released"))
            }
        });
        let mut progress = match progress_from(&input.phases) {
            Ok(progress) => progress,
            Err(error) => {
                tracing::warn!("the run reported malformed phases: {error:#}");
                ReviewRunProgress::new()
            }
        };
        progress.dispose(if !reaping.all_released() {
            ReviewDisposition::Held
        } else if input.keep {
            ReviewDisposition::Kept
        } else {
            ReviewDisposition::Released
        });
        if let Some(sessions) = sessions {
            for (child, state) in fan_out
                .children()
                .iter()
                .map(|(id, child)| (id.clone(), child.session_status()))
                .collect::<Vec<_>>()
            {
                sessions.set_reviewer_state(&child, state).await;
            }
        }

        let elapsed = self.started.elapsed();
        let run_so_far = fan_out.finished_run(elapsed).unwrap_or_else(|| {
            FinishedRun::session(&self.run_id, "review", TerminalOutcome::Failed, elapsed)
        });
        let finished_run =
            run_so_far.with_run_steps(progress.run_steps(input.unexplained_reviewer_failure));
        let attempts: Vec<_> = input.attempts.iter().map(AttemptEvent::to_report).collect();
        match reports_dir().and_then(|dir| {
            finish_report_with_progress(
                &dir,
                &finished_run,
                &input.workspaces,
                &review_artifact_coordinate_paths(&self.run_dir),
                Some(self.loop_mode.as_str()),
                input.loop_resolution.as_deref(),
                &ReportProgress {
                    phase: None,
                    disposition: progress.disposition().map(ReviewDisposition::as_str),
                    attempts: &attempts,
                    failure: input.failure.as_deref(),
                    conclusion: None,
                    ..ReportProgress::default()
                },
            )
        }) {
            Ok(report) => {
                println!("\n{}", report.verdict());
                if let Some(retries) = report.attempt_summary() {
                    println!("{retries}");
                }
                println!("{}", report.next_action());
            }
            Err(error) => tracing::warn!("could not assemble the run's session report: {error:#}"),
        }
        // One event for the run, never one per reviewer, and only now that the
        // run is over.
        if let Some(channel) = ProgressChannel::attach(sessions.map(RunSessions::run_id)).await {
            channel.publish_finished(&finished_run).await;
        }
        if let Some(sessions) = sessions {
            sessions
                .finish_run_with_phases(
                    finished_run.outcome,
                    reaping.all_released(),
                    &progress.pending_phases(),
                )
                .await;
        }
        if !reaping.all_released() {
            tracing::warn!(
                "the review run stays non-terminal because {} child workspace(s) were not \
                 released: {}",
                reaping.failures.len(),
                fan_out.children_not_released().join(", ")
            );
        }
    }

    /// The terminal state of a run that did not reach a teardown of its own: an
    /// in-place run, which allocates no per-reviewer resources, or a run that
    /// failed before its reviewers' resources existed.
    ///
    /// The report is finished only while it still reads `running`, so the
    /// detailed report a run assembled is never overwritten with a bare
    /// outcome; and the retry counts survive this path too, because a run that
    /// died early is a run whose caller has nothing but this report.
    async fn settle(
        &self,
        failed: bool,
        failure: Option<&str>,
        attempts: &[AttemptEvent],
        events: &[RunEvent],
    ) {
        // In-place runs still have reviewers. Preserve their last terminal
        // outcomes; a missing outcome is cancelled, never an implicit pass.
        let workers = self
            .reviewers
            .iter()
            .map(|id| {
                let outcome = events
                    .iter()
                    .rev()
                    .find_map(|event| match event {
                        RunEvent::Reviewer {
                            reviewer,
                            state,
                            outcome,
                            ..
                        } if reviewer == id && state == "finished" => outcome.as_deref(),
                        _ => None,
                    })
                    .and_then(|value| outcome_from(value).ok())
                    .unwrap_or(TerminalOutcome::Cancelled);
                let mut worker = ah_notification_routing::WorkerVerdict::new(id, outcome);
                worker.narrative = crate::session_report::harvest_narrative(
                    &self.run_dir.join(format!("ah-review-{id}.json")),
                );
                worker
            })
            .collect::<Vec<_>>();
        let had_reviewers = events.iter().any(|event| matches!(event, RunEvent::Reviewer { .. }));
        let worker_failed = workers.iter().any(|worker| worker.outcome == TerminalOutcome::Failed);
        let worker_summary = workers
            .iter()
            .filter(|worker| worker.outcome != TerminalOutcome::Succeeded)
            .map(|worker| format!("{} {}", worker.id, worker.outcome.as_str()))
            .collect::<Vec<_>>()
            .join(", ");
        let mut finished = FinishedRun::fan_out(
            &self.run_id,
            "review",
            "reviewers",
            workers,
            self.started.elapsed(),
        );
        if failed && !worker_failed {
            finished = finished.with_run_steps(vec![RunStep::failed(if had_reviewers {
                "review execution"
            } else {
                "review setup"
            })]);
        }
        let outcome = finished.outcome;
        let mut artifacts = review_artifact_coordinate_paths(&self.run_dir)
            .into_iter()
            .filter(|(_, path)| path.exists())
            .collect::<Vec<_>>();
        for reviewer in &self.reviewers {
            let path = self.run_dir.join(format!("ah-review-{reviewer}.json"));
            if path.is_file() {
                artifacts.push(("reviewer report", path));
            }
        }
        let failure = failure
            .or_else(|| (!worker_summary.is_empty() && failed).then_some(worker_summary.as_str()));
        let sessions = self.sessions.as_ref();
        if let Some(sessions) = sessions {
            sessions.remember_reviewers(&self.reviewers);
        }
        if let Ok(dir) = reports_dir() {
            if matches!(load_report(&dir, &self.run_id), Ok(report) if report.is_running()) {
                let attempts: Vec<_> = attempts.iter().map(AttemptEvent::to_report).collect();
                if let Err(report_error) = finish_report_with_progress(
                    &dir,
                    &finished,
                    &BTreeMap::new(),
                    &artifacts,
                    None,
                    None,
                    &ReportProgress {
                        phase: None,
                        disposition: None,
                        attempts: &attempts,
                        failure,
                        conclusion: None,
                        ..ReportProgress::default()
                    },
                ) {
                    tracing::warn!(
                        "could not finish the report of a run that never reported: {report_error:#}"
                    );
                }
                if let Some(channel) =
                    ProgressChannel::attach(sessions.map(RunSessions::run_id)).await
                {
                    channel.publish_finished(&finished).await;
                }
            }
        }
        if let Some(sessions) = sessions {
            sessions.finish_run(outcome, true).await;
        }
    }
}

/// Read the complete lines appended to `file` since `offset`, carrying a
/// partial last line over to the next read.
fn read_new_events(file: &Path, offset: &mut u64, partial: &mut String) -> Vec<RunEvent> {
    let Ok(mut handle) = std::fs::File::open(file) else {
        return Vec::new();
    };
    if handle.seek(std::io::SeekFrom::Start(*offset)).is_err() {
        return Vec::new();
    }
    let mut reader = std::io::BufReader::new(handle);
    let mut events = Vec::new();
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(read) => {
                *offset += read as u64;
                if !line.ends_with('\n') {
                    partial.push_str(&line);
                    break;
                }
                let complete = std::mem::take(partial) + line.trim_end();
                if complete.trim().is_empty() {
                    continue;
                }
                match serde_json::from_str::<RunEvent>(&complete) {
                    Ok(event) => events.push(event),
                    Err(error) => tracing::warn!("ignored a malformed review run event: {error}"),
                }
            }
            Err(_) => break,
        }
    }
    events
}

#[cfg(test)]
mod tests {
    use super::*;

    // Exercises the production settlement and persisted report, without a daemon:
    // the event stream is precisely what the loop writes for an in-place failure.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn in_place_failure_preserves_failed_and_cancelled_reviewers() {
        let _env = crate::test_env::EnvSnapshot::take();
        use super::super::test_support::{TestEnvVarGuard, log_failure_hint, write_test_log};
        let home = tempfile::tempdir().unwrap();
        let _home = TestEnvVarGuard::set("AH_HOME", home.path().to_str().unwrap());
        let run = ReviewRun {
            run_dir: home.path().join("run"),
            run_id: "git-dir-review-regression".into(),
            reviewers: vec!["security".into(), "architecture".into(), "idioms".into()],
            sessions: None,
            agent: AgentSoftware::Codex,
            loop_mode: "off".into(),
            started: Instant::now(),
        };
        std::fs::create_dir_all(&run.run_dir).unwrap();
        let worker_report = run.run_dir.join("ah-review-security.json");
        std::fs::write(
            &worker_report,
            r#"{"summary":"unsafe Git metadata link","verdict":"fail"}"#,
        )
        .unwrap();
        run.start_report(&BTreeMap::new());
        let events = [
            r#"{"event":"reviewer","reviewer":"security","state":"finished","outcome":"failed"}"#,
            r#"{"event":"reviewer","reviewer":"architecture","state":"finished","outcome":"cancelled"}"#,
            r#"{"event":"reviewer","reviewer":"idioms","state":"finished","outcome":"cancelled"}"#,
            r#"{"event":"settled","failed":true}"#,
        ].iter().map(|event| serde_json::from_str(event).unwrap()).collect::<Vec<_>>();
        run.settle_from(&events).await;
        let report = load_report(&reports_dir().unwrap(), &run.run_id).unwrap();
        let log = write_test_log(
            "in-place-failure-workers",
            &serde_json::to_string_pretty(&report).unwrap(),
        );
        let hint = log_failure_hint(&log);
        assert_eq!(report.tally.failed, 1, "{hint}");
        assert_eq!(report.tally.cancelled, 2, "{hint}");
        assert!(report.next_action().contains("security"), "{hint}");
        assert!(
            !report.next_action().contains("every worker passed"),
            "{hint}"
        );
        assert!(!report.verdict().contains("review setup"), "{hint}");
        assert_eq!(
            report.workers[0].narrative.as_deref(),
            Some("unsafe Git metadata link"),
            "{hint}"
        );
        let artifacts = serde_json::to_string(&report.artifacts).unwrap();
        assert!(artifacts.contains("ah-review-security.json"), "{hint}");
        assert!(!artifacts.contains("parallel-reviewers.json"), "{hint}");
    }

    // The loop failed its setup before any reviewer started: the report names
    // setup and the loop's reason, and no reviewer reads as passed.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn a_setup_failure_in_the_loop_reports_setup_and_the_reason() {
        let _env = crate::test_env::EnvSnapshot::take();
        use super::super::test_support::{TestEnvVarGuard, log_failure_hint, write_test_log};
        let home = tempfile::tempdir().unwrap();
        let _home = TestEnvVarGuard::set("AH_HOME", home.path().to_str().unwrap());
        let run = ReviewRun {
            run_dir: home.path().join("run"),
            run_id: "git-dir-review-setup-regression".into(),
            reviewers: vec!["security".into(), "architecture".into()],
            sessions: None,
            agent: AgentSoftware::Codex,
            loop_mode: "off".into(),
            started: Instant::now(),
        };
        std::fs::create_dir_all(&run.run_dir).unwrap();
        run.start_report(&BTreeMap::new());
        let events = [r#"{"event":"settled","failed":true,"failure":"review setup: no launch slot for codex at /w/x"}"#]
            .iter()
            .map(|event| serde_json::from_str(event).unwrap())
            .collect::<Vec<_>>();
        run.settle_from(&events).await;
        let report = load_report(&reports_dir().unwrap(), &run.run_id).unwrap();
        let log = write_test_log(
            "setup-failure-in-the-loop",
            &serde_json::to_string_pretty(&report).unwrap(),
        );
        let hint = log_failure_hint(&log);
        assert_eq!(report.outcome.as_deref(), Some("failed"), "{hint}");
        assert_eq!(report.tally.succeeded, 0, "{hint}");
        assert!(report.verdict().contains("review setup"), "{hint}");
        assert!(
            report.next_action().contains("no launch slot for codex at /w/x"),
            "{hint}"
        );
        assert!(!report.next_action().contains("passed"), "{hint}");
    }

    /// The phase vocabulary the loop speaks is the report's own: every phase
    /// name parses, an unknown one is refused, and a phase the loop leaves out
    /// stays pending — so a loop that forgot a phase reads as a run that is
    /// not finished, never as one that is.
    #[test]
    #[serial_test::parallel(env)]
    fn the_loops_phase_states_map_onto_the_report_vocabulary() {
        let mut phases = BTreeMap::new();
        phases.insert("reviewers".to_string(), "succeeded".to_string());
        phases.insert("collection".to_string(), "failed".to_string());
        let progress = progress_from(&phases).expect("known phases parse");
        assert_eq!(
            progress.state(ReviewPhase::Reviewers),
            ReviewPhaseState::Succeeded
        );
        assert_eq!(
            progress.state(ReviewPhase::Collection),
            ReviewPhaseState::Failed
        );
        assert_eq!(
            progress.state(ReviewPhase::Merge),
            ReviewPhaseState::Pending
        );
        assert_eq!(progress.phase_name(), Some("merge"));
        assert!(
            progress.pending_phases().contains(&"merge"),
            "a pending phase keeps the run open"
        );

        phases.insert("dispatch".to_string(), "succeeded".to_string());
        assert!(
            progress_from(&phases).is_err(),
            "an unknown phase is refused"
        );
    }

    /// The event file is read incrementally: a line the loop is still writing
    /// is carried over rather than parsed half-written, and a malformed line is
    /// skipped rather than ending the run's account.
    #[test]
    #[serial_test::parallel(env)]
    fn events_are_read_whole_lines_at_a_time() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("events.jsonl");
        std::fs::write(
            &file,
            "{\"event\":\"settled\",\"failed\":false}\nnot json\n{\"event\":\"progr",
        )
        .expect("write events");
        let mut offset = 0;
        let mut partial = String::new();
        let first = read_new_events(&file, &mut offset, &mut partial);
        assert_eq!(first.len(), 1);
        assert!(matches!(first[0], RunEvent::Settled { failed: false, .. }));
        let mut handle = std::fs::OpenOptions::new().append(true).open(&file).expect("append");
        std::io::Write::write_all(&mut handle, b"ess\",\"phases\":{}}\n").expect("finish line");
        let second = read_new_events(&file, &mut offset, &mut partial);
        assert_eq!(second.len(), 1);
        assert!(matches!(second[0], RunEvent::Progress { .. }));
    }
}
