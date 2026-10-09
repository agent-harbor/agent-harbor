// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah review step <op>` — the surface the ah-lib review loop drives.
//!
//! `ah-lib/loops/review-fan-out.ts` sequences a review run. Each operation here
//! is ONE step of it, run in its own process, and none of them decides what
//! happens next: the loop decides whether reviewers share the checkout or get
//! workspaces of their own, how many run at once, whether a reviewer is nudged
//! again, whether its branch is collected, how a conflict between reviewers is
//! settled, what is kept for a human, and what the run's outcome is. That is
//! the line `crates/ah-cli/tests/review_is_a_workflow.rs` guards.
//!
//! ## The contract
//!
//! Every operation takes the invocation's own flags (`ReviewCommonArgs`, plus
//! `--mode`, `--target` and `--path`), so it sees exactly what the operator
//! typed, and the operation's own flags. Structured input — reviewer plans,
//! verdicts, phase states — arrives as JSON on **stdin**, from the loop's
//! memory, and never through a file in the run directory: reviewers can write
//! there, and a plan read back from it is a launch command a reviewer chose.
//! Structured output is written to `--result-file` as `{"ok": true, …}` or
//! `{"ok": false, "error": "…"}`; stdout and stderr stay the operator's
//! terminal, so everything the machinery has always printed still reaches it.
//!
//! | op           | does                                                              |
//! |--------------|-------------------------------------------------------------------|
//! | `begin`      | validate, create the run directory, register the run and reviewers |
//! | `start`      | private recording daemon, banner, the run's report                 |
//! | `dry-run`    | render prompts and print the commands a run would launch           |
//! | `prepare`    | credentials, workspaces, prompts and launch commands per reviewer  |
//! | `setup`      | claim the run directory for the loop, report the workspaces        |
//! | `progress`   | record the live phase and the retry counts on the report           |
//! | `launch`     | run one reviewer once                                             |
//! | `panes`      | launch reviewers in multiplexer panes                             |
//! | `check`      | read and judge one reviewer's report (the schema gate's check)     |
//! | `nudge`      | deliver one schema-gate nudge and wait for the next turn           |
//! | `accept`     | the final gate on one reviewer's report                            |
//! | `session`    | move reviewer session rows                                        |
//! | `slow`       | publish `session.slow` once the threshold has passed               |
//! | `merge`      | the coordinator merge, with the `--loop` resolver                  |
//! | `complete`   | `--merge-policy` / `--push-policy`                                |
//! | `harvest`    | every reviewer's verdict and narrative, before teardown            |
//! | `teardown`   | release (or keep) the reviewers' workspaces                       |
//! | `finish`     | the run's terminal state: session rows, report, `session.finished` |
//! | `settle`     | terminal state for a run that ended before `finish`               |
//! | `daemon-stop`| stop the private recording daemon and scrub its credentials        |
//! | `release`    | remove reviewers' credential projections                           |

#![allow(clippy::disallowed_methods)] // a step narrates itself on stdout

use std::collections::BTreeMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_lib_loader::AhLib;
use ah_notification_routing::{
    FanOutParent, FinishedRun, RunStep, TerminalOutcome, spawn_announcement,
};
use anyhow::Context as _;
use clap::{Args, ValueEnum};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::conflict::{
    REVIEW_CONFLICT_TEMPLATE_PATH, ReviewConflictLoop, validate_review_loop_mode,
};
use super::dispatch::ReviewRequest;
use super::machinery::{
    OriginalHead, ParallelReviewerRun, PreparedReviewWorkspace, ReviewDisposition,
    ReviewLauncherConflictResolver, ReviewMergeOutcome, ReviewNudgeAttempt, ReviewPhase,
    ReviewPhaseState, ReviewRecordingDaemonGuard, ReviewRunLifetime, ReviewRunProgress,
    ReviewSubject, ReviewerConsole, accept_reviewer_report,
    append_remote_patch_handoff_instructions, apply_review_completion_policy, build_launcher_args,
    build_launcher_args_with_account, build_prompt_package, build_review_multiplexer,
    build_review_shell_command, build_reviewer_prompt_with_report_path, capture_original_head,
    check_reviewer_report, cleanup_review_run_resources, cleanup_review_workspaces,
    deliver_reviewer_nudge, format_command_for_display, git_repo_root,
    launch_parallel_review_panes, launch_reviewer_once, launcher_for_agent,
    merge_review_branches_from_plans, prepare_review_credential_projection,
    prepare_review_starting_point_provenance, prepare_review_workspace,
    release_review_credential_projection, resolve_per_reviewer_accounts, resolve_reviewers,
    review_ah_lib_for_repo, review_artifact_coordinate_paths, review_artifact_coordinates,
    review_cleanup_targets_from_plans, review_conflict_sides, review_loop_summary,
    review_merge_failure_message,
    review_recording_daemon_reviewer_env_for_output_with_workspace_provider,
    review_recording_daemon_reviewer_env_for_reviewer_with_workspace_provider,
    review_recording_workspace_provider, review_run_dir, review_run_id, review_subject,
    review_uses_multiplexer, review_worker_verdicts, review_workspaces, reviewer_console_log_path,
    reviewer_launcher_working_copy, uses_remote_review_sandbox, validate_live_review_launch,
    validate_review_configuration, validate_reviewers, write_owner_only_file, write_prompt_files,
};
use super::{ReviewCommonArgs, ReviewSubjectKind};
use crate::run_sessions::RunSessions;
use crate::session_progress::{ProgressChannel, slow_poll_interval, slow_threshold_for};
use crate::session_report::{
    ReportProgress, finish_report_with_progress, load_report, record_report_progress, reports_dir,
    start_report,
};
use ah_fs_snapshots::WorkingCopyMode;

/// One mechanical step of a review run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum ReviewStepOp {
    Begin,
    Start,
    DryRun,
    Prepare,
    Setup,
    Progress,
    Launch,
    Panes,
    Check,
    Nudge,
    Accept,
    Session,
    Slow,
    Merge,
    Complete,
    Harvest,
    Teardown,
    Finish,
    Settle,
    DaemonStop,
    Release,
}

/// How a run's reviewers are laid out, which decides the shape of their plans.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum PlanShape {
    /// Sequentially in the caller's own checkout, one reviewer at a time, with
    /// prompts under `--prompt-dir`: `ah review`'s default shape.
    Direct,
    /// Each reviewer in a prepared workspace (or the caller's checkout shared
    /// on purpose), with a manifest, archived prompts and reports, and a
    /// collection, merge and teardown afterwards.
    Prepared,
}

/// `ah review step <op>`.
#[derive(Args, Clone, Debug)]
pub struct ReviewStepArgs {
    /// The step to run.
    #[arg(value_enum)]
    pub(crate) op: ReviewStepOp,

    /// `changes` or `codebase`.
    #[arg(long, value_enum)]
    pub(crate) mode: Option<ReviewSubjectKind>,

    /// The `ah review changes` target.
    #[arg(long)]
    pub(crate) target: Option<String>,

    /// The invocation's pathspecs.
    #[arg(long = "path", value_name = "PATH")]
    pub(crate) paths: Vec<PathBuf>,

    /// The run directory `begin` created.
    #[arg(long)]
    pub(crate) run_dir: Option<PathBuf>,

    /// Reviewer sessions the loop will run at once. (Not `--concurrency`,
    /// which is the concurrency reviewer's shortcut flag.)
    #[arg(long = "active-reviewers")]
    pub(crate) active_reviewers: Option<usize>,

    /// The plans' shape (`dry-run`, `prepare`, `accept`).
    #[arg(long, value_enum)]
    pub(crate) shape: Option<PlanShape>,

    /// Where a launched reviewer's console goes (`launch`).
    #[arg(long, value_enum)]
    pub(crate) console: Option<ReviewerConsole>,

    /// The process that owns the run (`setup`), and whose liveness keeps the
    /// reviewers' session-owned workspaces (`prepare`).
    #[arg(long)]
    pub(crate) owner_pid: Option<u32>,

    /// The private recording daemon's pid, as `start` captured it before any
    /// reviewer ran (`daemon-stop`).
    #[arg(long)]
    pub(crate) daemon_pid: Option<u32>,

    /// Keep the reviewers' workspaces (`teardown`, `finish`).
    #[arg(long)]
    pub(crate) keep: bool,

    /// Milliseconds the run has been going (`slow`, `finish`, `settle`).
    #[arg(long)]
    pub(crate) elapsed_ms: Option<u64>,

    /// Where to write this step's JSON result.
    #[arg(long)]
    pub(crate) result_file: Option<PathBuf>,

    #[command(flatten)]
    pub(crate) common: ReviewCommonArgs,
}

impl ReviewStepArgs {
    fn request(&self) -> anyhow::Result<ReviewRequest> {
        Ok(ReviewRequest {
            mode: self.mode.context("--mode is required for this step")?,
            target: self.target.clone(),
            paths: self.paths.clone(),
            common: self.common.clone(),
        })
    }

    fn run_dir(&self) -> anyhow::Result<&Path> {
        self.run_dir.as_deref().context("--run-dir is required for this step")
    }

    fn run_id(&self) -> anyhow::Result<String> {
        Ok(review_run_id(self.run_dir()?).to_string())
    }

    fn elapsed(&self) -> Duration {
        Duration::from_millis(self.elapsed_ms.unwrap_or(0))
    }
}

/// Run one step and write its result.
///
/// A step that fails still writes a result — `{"ok": false, "error": …}` with
/// the whole error chain — and exits non-zero, so the loop can fold the
/// failure into the run's outcome with the words the machinery used.
pub(crate) async fn run(args: ReviewStepArgs, ah_lib: &AhLib) -> anyhow::Result<()> {
    let result_file = args.result_file.clone();
    let outcome = run_op(&args, ah_lib).await;
    let document = match &outcome {
        Ok(value) => {
            let mut value = value.clone();
            if let Value::Object(map) = &mut value {
                map.insert("ok".to_string(), Value::Bool(true));
            }
            value
        }
        Err(error) => json!({ "ok": false, "error": format!("{error:#}") }),
    };
    if let Some(path) = result_file {
        let rendered = serde_json::to_vec(&document).context("serialize the step's result")?;
        write_owner_only_file(&path, rendered)
            .with_context(|| format!("write the step's result to {}", path.display()))?;
    }
    outcome.map(|_| ())
}

fn read_input<T: serde::de::DeserializeOwned>() -> anyhow::Result<T> {
    let mut raw = String::new();
    std::io::stdin()
        .read_to_string(&mut raw)
        .context("read the step's input from stdin")?;
    serde_json::from_str(&raw).context("parse the step's input")
}

async fn run_op(args: &ReviewStepArgs, ah_lib: &AhLib) -> anyhow::Result<Value> {
    match args.op {
        ReviewStepOp::Begin => op_begin(args).await,
        ReviewStepOp::Start => op_start(args).await,
        ReviewStepOp::DryRun => op_dry_run(args, ah_lib).await,
        ReviewStepOp::Prepare => op_prepare(args, ah_lib).await,
        ReviewStepOp::Setup => op_setup(args),
        ReviewStepOp::Progress => op_progress(args),
        ReviewStepOp::Launch => op_launch(args).await,
        ReviewStepOp::Panes => op_panes(args),
        ReviewStepOp::Check => op_check(),
        ReviewStepOp::Nudge => op_nudge().await,
        ReviewStepOp::Accept => op_accept(args),
        ReviewStepOp::Session => op_session(args).await,
        ReviewStepOp::Slow => op_slow(args).await,
        ReviewStepOp::Merge => op_merge(args, ah_lib).await,
        ReviewStepOp::Complete => op_complete(args).await,
        ReviewStepOp::Harvest => op_harvest(args).await,
        ReviewStepOp::Teardown => op_teardown(args).await,
        ReviewStepOp::Finish => op_finish(args).await,
        ReviewStepOp::Settle => op_settle(args).await,
        ReviewStepOp::DaemonStop => op_daemon_stop(args),
        ReviewStepOp::Release => op_release(),
    }
}

// ---------------------------------------------------------------------------
// begin
// ---------------------------------------------------------------------------

/// What the run's first step established.
pub(crate) struct Begun {
    pub(crate) run_dir: PathBuf,
    pub(crate) run_id: String,
    pub(crate) repo_root: PathBuf,
    pub(crate) reviewers: Vec<String>,
    pub(crate) subject: ReviewSubject,
    pub(crate) sessions: Option<RunSessions>,
}

/// The run's first step: refuse what must cost nothing, then give the run an
/// identity.
///
/// Every refusal comes before the run directory exists — unknown reviewers,
/// `--jobs 0`, execution-target selectors the launcher would drop, a
/// completion policy the working copy cannot honour, `--loop program`. Then
/// the run directory is created, and — unless this is a dry run — the run
/// registers a session of its own whose id is the run id, with its reviewers
/// as children, so `ah session report|show <run-id>` resolve from this moment
/// and no execution shape can omit the children.
///
/// `Ok(None)` is a `changes` review with nothing to review.
pub(crate) async fn begin_run(request: &ReviewRequest) -> anyhow::Result<Option<Begun>> {
    let repo_root = git_repo_root()?;
    let subject = review_subject(request.mode, request.target.as_deref(), &request.paths)?;
    if subject.is_empty_changeset() {
        return Ok(None);
    }
    let common = &request.common;
    let reviewers = resolve_reviewers(common);
    validate_reviewers(&reviewers)?;
    validate_review_configuration(common)?;
    validate_review_loop_mode(common.loop_mode)?;
    let run_dir = review_run_dir(common, &repo_root);
    std::fs::create_dir_all(&run_dir)
        .with_context(|| format!("failed to create review output dir {}", run_dir.display()))?;
    let run_id = review_run_id(&run_dir).to_string();

    let sessions = if common.dry_run {
        None
    } else {
        let sessions = RunSessions::open(&run_id).await;
        if let Some(sessions) = sessions.as_ref() {
            sessions
                .register_run(&subject.summary, &repo_root, common.agent, &reviewers)
                .await;
            // Each child records the caller's checkout as its workspace, which
            // is where an in-place reviewer really runs; a prepared reviewer is
            // re-registered with its own workspace and console log by `prepare`.
            sessions.register_reviewers(&reviewers, &repo_root, common.agent).await;
        }
        sessions
    };
    Ok(Some(Begun {
        run_dir,
        run_id,
        repo_root,
        reviewers,
        subject,
        sessions,
    }))
}

async fn op_begin(args: &ReviewStepArgs) -> anyhow::Result<Value> {
    let request = args.request()?;
    let Some(begun) = begin_run(&request).await? else {
        return Ok(json!({ "empty": true }));
    };
    let launcher = launcher_for_agent(args.common.agent)?;
    let threshold = slow_threshold_for(
        "review",
        Some(&begun.repo_root),
        args.common.slow_threshold.as_deref(),
    );
    Ok(json!({
        "empty": false,
        "runId": begun.run_id,
        "runDir": begun.run_dir,
        "repoRoot": begun.repo_root,
        "reviewers": begun.reviewers,
        "scopeLabel": begun.subject.scope_label(),
        "summary": begun.subject.summary,
        "launcher": {
            "subcommand": launcher.subcommand,
            "maxDefaultConcurrent": launcher.max_default_concurrent,
        },
        "remoteSandbox": uses_remote_review_sandbox(&args.common),
        "usesMultiplexer": review_uses_multiplexer(std::io::IsTerminal::is_terminal(&std::io::stdout())),
        "slow": {
            "thresholdMs": u64::try_from(threshold.as_millis()).unwrap_or(u64::MAX),
            "pollMs": u64::try_from(slow_poll_interval(threshold).as_millis()).unwrap_or(u64::MAX),
        },
    }))
}

// ---------------------------------------------------------------------------
// start
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartInput {
    reviewers: Vec<String>,
    scope_label: String,
    summary: String,
}

/// Bring up what every reviewer launch needs, then announce the run.
///
/// The private recording daemon is started and its pid captured **before any
/// reviewer runs**, and handed to the loop: the teardown must never re-read a
/// pid file a reviewer could have rewritten and signal whatever it names. A
/// failure here releases what was started, combined with the failure that
/// caused it.
async fn op_start(args: &ReviewStepArgs) -> anyhow::Result<Value> {
    let input: StartInput = read_input()?;
    let run_dir = args.run_dir()?;
    let run_id = args.run_id()?;
    let common = &args.common;
    let concurrency = args.active_reviewers.unwrap_or(1).max(1);
    let repo_root = git_repo_root()?;

    let mut daemon_pid = None;
    if !common.dry_run {
        let mut guard = ReviewRecordingDaemonGuard::new(run_dir, common.agent)?;
        let started: anyhow::Result<()> = async {
            prepare_review_starting_point_provenance(common, &repo_root, run_dir).await?;
            validate_live_review_launch(common, concurrency, run_dir).await?;
            guard.capture_daemon_pid()?;
            Ok(())
        }
        .await;
        if let Err(error) = started {
            return Err(combine_with_daemon_cleanup(Err(error), guard.cleanup())
                .expect_err("a failed start stays failed"));
        }
        daemon_pid = Some(guard.hand_to_loop());
    }

    println!("Review scope: {}", input.scope_label);
    println!("Review target:\n{}\n", input.summary);
    println!(
        "Running {} reviewer(s) with concurrency {} via ah {}: {}",
        input.reviewers.len(),
        concurrency,
        launcher_for_agent(common.agent)?.subcommand,
        input.reviewers.join(", ")
    );
    println!(
        "Completion policy: merge={}, push={}",
        common.merge_policy.as_str(),
        common.push_policy.as_str()
    );
    // Printed next to the completion policy and never merged into it: they are
    // different decisions (who resolves a conflict between reviewers, versus
    // whether the coordinator branch lands).
    println!(
        "Loop mode: {} ({})",
        common.loop_mode.as_str(),
        review_loop_summary(common.loop_mode)
    );
    // What a supervising reader is told, per
    // `specs/Agent-Notification-Channel.md` § "What the start command says":
    // the id, the one command that turns the run into an answer, and —
    // conditionally — the notification.
    println!();
    println!(
        "{}",
        spawn_announcement(
            "review",
            &run_id,
            &format!("{} reviewer(s)", input.reviewers.len()),
            &review_artifact_coordinates(run_dir, concurrency),
            common.verbose,
        )
    );

    // The run's report exists from here — before the execution shape is
    // branched on — so that no shape can omit it.
    if !common.dry_run {
        if let Err(error) = reports_dir().and_then(|dir| {
            start_report(
                &dir,
                &run_id,
                "review",
                "reviewers",
                &input.reviewers,
                &BTreeMap::new(),
                &review_artifact_coordinate_paths(run_dir),
            )
            .map(|_| ())
        }) {
            // Never fatal: a run that cannot write its report must still run.
            tracing::warn!("could not start the run's session report: {error:#}");
        }
        record_progress(&run_id, &ReviewRunProgress::new(), &[]);
    }
    Ok(json!({ "daemonPid": daemon_pid }))
}

/// A run's result combined with its recording daemon's teardown.
pub(crate) fn combine_with_daemon_cleanup(
    review_result: anyhow::Result<()>,
    cleanup_result: anyhow::Result<()>,
) -> anyhow::Result<()> {
    match (review_result, cleanup_result) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(review_error), Ok(())) => Err(review_error),
        (Ok(()), Err(cleanup_error)) => Err(cleanup_error)
            .context("review completed but private recording-daemon cleanup failed"),
        (Err(review_error), Err(cleanup_error)) => Err(review_error).context(format!(
            "private recording-daemon cleanup also failed: {cleanup_error:#}"
        )),
    }
}

// ---------------------------------------------------------------------------
// dry-run
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct ReviewersInput {
    reviewers: Vec<String>,
}

/// Render every reviewer's prompt and print the launch it would get.
async fn op_dry_run(args: &ReviewStepArgs, ah_lib: &AhLib) -> anyhow::Result<Value> {
    let input: ReviewersInput = read_input()?;
    let request = args.request()?;
    let run_dir = args.run_dir()?;
    let repo_root = git_repo_root()?;
    let common = &args.common;
    let working_copy = common.working_copy.unwrap_or(WorkingCopyMode::InPlace);
    // The loop's decision, not re-derived here: the plan a dry run prints is
    // the shape the loop would run.
    let uses_prepared_workspaces = matches!(
        args.shape.context("--shape is required for dry-run")?,
        PlanShape::Prepared
    );
    let review_ah_lib = review_ah_lib_for_repo(ah_lib, &repo_root);
    let subject = review_subject(request.mode, request.target.as_deref(), &request.paths)?;

    let prompt_package = build_prompt_package(
        &review_ah_lib,
        &subject,
        common,
        &request.paths,
        run_dir,
        &input.reviewers,
    )?;
    let reviewer_runs = write_prompt_files(common, run_dir, &prompt_package)?;
    if common.print_prompts {
        for prompt in &prompt_package {
            println!("\n--- BEGIN {} PROMPT ---\n", prompt.reviewer);
            println!("{}", prompt.body);
            println!("\n--- END {} PROMPT ---\n", prompt.reviewer);
        }
    }
    let per_reviewer_accounts =
        resolve_per_reviewer_accounts(subject.kind, common, &input.reviewers, chrono::Utc::now())
            .await?;
    println!("\n--- Dry Run ---");
    for (reviewer_index, run) in reviewer_runs.iter().enumerate() {
        let dry_run_working_copy = if uses_prepared_workspaces {
            WorkingCopyMode::InPlace
        } else {
            working_copy
        };
        let dry_run_repo_root = if uses_prepared_workspaces {
            Path::new("<prepared-workspace>")
        } else {
            repo_root.as_path()
        };
        if uses_prepared_workspaces {
            println!(
                "{} workspace: ah branch create --json --cwd {} --working-copy {}",
                run.reviewer,
                repo_root.display(),
                working_copy.as_str()
            );
        }
        let account_override =
            per_reviewer_accounts.get(reviewer_index).and_then(|opt| opt.as_deref());
        let launch = build_launcher_args_with_account(
            common,
            &run.prompt_file,
            dry_run_repo_root,
            dry_run_working_copy,
            &[],
            account_override,
        )?;
        println!("{}: {}", run.reviewer, format_command_for_display(&launch));
        println!("  prompt: {}", run.prompt_file.display());
        println!("  report: {}", run.output_file.display());
    }
    Ok(json!({}))
}

// ---------------------------------------------------------------------------
// prepare
// ---------------------------------------------------------------------------

/// Build every reviewer's plan.
///
/// `direct`: prompts under `--prompt-dir` (default `<run-dir>/prompts`), the
/// caller's checkout as every reviewer's workspace, reports in the run
/// directory. `prepared`: per-reviewer account assignment, a credential
/// projection, a workspace prepared through `ah branch create`, prompts written
/// inside it and archived under `<run-dir>/prompts`, and the multiplexer
/// command — exactly the plan the Rust loop body built. A preparation that
/// fails part-way releases the workspaces and projections it already made,
/// because no reviewer has run in them yet.
async fn op_prepare(args: &ReviewStepArgs, ah_lib: &AhLib) -> anyhow::Result<Value> {
    let input: ReviewersInput = read_input()?;
    let request = args.request()?;
    let run_dir = args.run_dir()?;
    let repo_root = git_repo_root()?;
    let review_ah_lib = review_ah_lib_for_repo(ah_lib, &repo_root);
    let subject = review_subject(request.mode, request.target.as_deref(), &request.paths)?;
    let shape = args.shape.context("--shape is required for prepare")?;
    let mut plans: Vec<ParallelReviewerRun> = Vec::new();
    let built = match shape {
        PlanShape::Direct => {
            build_direct_plans(
                &request,
                &review_ah_lib,
                &subject,
                &input.reviewers,
                run_dir,
                &repo_root,
                &mut plans,
            )
            .await
        }
        PlanShape::Prepared => {
            build_prepared_plans(
                &request,
                &review_ah_lib,
                &subject,
                &input.reviewers,
                run_dir,
                &repo_root,
                args.owner_pid,
                &mut plans,
            )
            .await
        }
    };
    if let Err(error) = built {
        if matches!(shape, PlanShape::Prepared) {
            if let Err(cleanup_error) = cleanup_review_workspaces(
                &review_cleanup_targets_from_plans(&plans),
                &repo_root,
                run_dir,
                request.common.keep_workspaces,
                false,
            )
            .await
            {
                tracing::warn!(
                    "failed to clean partially prepared review workspaces after build error: \
                     {cleanup_error:#}"
                );
            }
        }
        release_projections(plans.iter().filter_map(|plan| plan.credential_projection.as_deref()));
        return Err(error);
    }

    // Each prepared child re-registered with the workspace it will really run
    // in, before the first reviewer is launched, so a reader that asks the
    // moment the run starts sees the whole fan-out.
    if matches!(shape, PlanShape::Prepared) && !request.common.dry_run {
        if let Some(sessions) = RunSessions::open(review_run_id(run_dir)).await {
            for plan in &plans {
                sessions
                    .register_reviewer(
                        &plan.reviewer,
                        &plan.workspace.exec_path,
                        Some(&reviewer_console_log_path(plan)),
                        request.common.agent,
                    )
                    .await;
            }
        }
    }
    Ok(json!({ "plans": plans }))
}

async fn build_direct_plans(
    request: &ReviewRequest,
    ah_lib: &AhLib,
    subject: &ReviewSubject,
    reviewers: &[String],
    run_dir: &Path,
    repo_root: &Path,
    plans: &mut Vec<ParallelReviewerRun>,
) -> anyhow::Result<()> {
    let common = &request.common;
    let working_copy = common.working_copy.unwrap_or(WorkingCopyMode::InPlace);
    let prompt_package =
        build_prompt_package(ah_lib, subject, common, &request.paths, run_dir, reviewers)?;
    let reviewer_runs = write_prompt_files(common, run_dir, &prompt_package)?;
    if common.print_prompts {
        for prompt in &prompt_package {
            println!("\n--- BEGIN {} PROMPT ---\n", prompt.reviewer);
            println!("{}", prompt.body);
            println!("\n--- END {} PROMPT ---\n", prompt.reviewer);
        }
    }
    let workspace_provider = review_recording_workspace_provider(common, working_copy);
    for run in reviewer_runs {
        let args = build_launcher_args(common, &run.prompt_file, repo_root, working_copy)?;
        let credential_projection =
            prepare_review_credential_projection(request.mode, common, common.account.as_deref())
                .await
                .with_context(|| format!("preparing credentials for {} reviewer", run.reviewer))?;
        let mut recording_env =
            review_recording_daemon_reviewer_env_for_output_with_workspace_provider(
                &run.output_file,
                &run.reviewer,
                workspace_provider.as_deref(),
            )
            .with_context(|| {
                format!(
                    "building review recording daemon environment for {}",
                    run.output_file.display()
                )
            })?;
        if let Some(projection) = credential_projection.as_ref() {
            projection.append_to_env(&mut recording_env);
        }
        plans.push(ParallelReviewerRun {
            status_file: run_dir.join(format!("ah-review-{}.status", run.reviewer)),
            reviewer: run.reviewer,
            workspace: PreparedReviewWorkspace {
                exec_path: repo_root.to_path_buf(),
                cleanup_token: None,
                working_copy: working_copy.as_str().to_string(),
                provider: "none".to_string(),
                task_branch: None,
                // No range to check fixes against: a reviewer in the caller's
                // own checkout is held to the report and schema gates only.
                base_commit: None,
            },
            archived_prompt_file: run.prompt_file.clone(),
            prompt_file: run.prompt_file,
            archived_output_file: run.output_file.clone(),
            output_file: run.output_file,
            remote_patch_file: None,
            agent: common.agent,
            args,
            command: String::new(),
            recording_env,
            credential_projection: credential_projection.map(|projection| projection.persist()),
        });
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn build_prepared_plans(
    request: &ReviewRequest,
    ah_lib: &AhLib,
    subject: &ReviewSubject,
    reviewers: &[String],
    run_dir: &Path,
    repo_root: &Path,
    owner_pid: Option<u32>,
    plans: &mut Vec<ParallelReviewerRun>,
) -> anyhow::Result<()> {
    let common = &request.common;
    let working_copy = common.working_copy.unwrap_or(WorkingCopyMode::InPlace);
    let run_id = review_run_id(run_dir);
    let archive_prompt_dir = run_dir.join("prompts");
    let archive_report_dir = run_dir.join("reports");
    std::fs::create_dir_all(&archive_prompt_dir).with_context(|| {
        format!(
            "failed to create review prompt archive {}",
            archive_prompt_dir.display()
        )
    })?;
    std::fs::create_dir_all(&archive_report_dir).with_context(|| {
        format!(
            "failed to create review report archive {}",
            archive_report_dir.display()
        )
    })?;

    // With `--account NAME` every reviewer pins to NAME. Without it, an `auto`
    // strategy with 2+ active accounts fans the reviewers out across accounts;
    // every other strategy leaves each launcher to resolve its own.
    let per_reviewer_accounts =
        resolve_per_reviewer_accounts(subject.kind, common, reviewers, chrono::Utc::now()).await?;
    for (reviewer_index, reviewer) in reviewers.iter().enumerate() {
        let account_override =
            per_reviewer_accounts.get(reviewer_index).and_then(|opt| opt.as_deref());
        let credential_projection = prepare_review_credential_projection(
            subject.kind,
            common,
            account_override.or(common.account.as_deref()),
        )
        .await
        .with_context(|| format!("preparing credentials for {reviewer} reviewer"))?;
        let workspace = prepare_review_workspace(
            common,
            repo_root,
            run_dir,
            reviewer,
            working_copy,
            owner_pid,
        )
        .await?;
        let workspace_run_dir = if matches!(working_copy, WorkingCopyMode::InPlace) {
            run_dir.to_path_buf()
        } else {
            workspace.exec_path.join("target").join("ah-review").join(run_id)
        };
        // From here a failure must still release the workspace just prepared.
        let rest: anyhow::Result<ParallelReviewerRun> = (|| {
            std::fs::create_dir_all(workspace_run_dir.join("prompts")).with_context(|| {
                format!(
                    "failed to create review dir {}",
                    workspace_run_dir.display()
                )
            })?;
            let output_file = workspace_run_dir.join(format!("ah-review-{reviewer}.json"));
            let prompt_output_file = output_file
                .strip_prefix(&workspace.exec_path)
                .unwrap_or(&output_file)
                .to_path_buf();
            let mut prompt = build_reviewer_prompt_with_report_path(
                ah_lib,
                subject,
                common,
                &request.paths,
                reviewer,
                &output_file,
                &prompt_output_file,
            )?;
            let remote_patch_file = if uses_remote_review_sandbox(common) {
                let patch_file = workspace_run_dir.join(format!("ah-review-{reviewer}.patch"));
                if let Some(base_commit) = workspace.base_commit.as_deref() {
                    let prompt_patch_file = patch_file
                        .strip_prefix(&workspace.exec_path)
                        .unwrap_or(&patch_file)
                        .to_path_buf();
                    append_remote_patch_handoff_instructions(
                        &mut prompt.body,
                        base_commit,
                        &prompt_patch_file,
                    );
                }
                Some(patch_file)
            } else {
                None
            };
            let prompt_file =
                workspace_run_dir.join("prompts").join(format!("{reviewer}.prompt.md"));
            write_owner_only_file(&prompt_file, &prompt.body)
                .with_context(|| format!("failed to write prompt {}", prompt_file.display()))?;
            let archived_prompt_file = archive_prompt_dir.join(format!("{reviewer}.prompt.md"));
            if archived_prompt_file != prompt_file {
                write_owner_only_file(&archived_prompt_file, &prompt.body).with_context(|| {
                    format!(
                        "failed to archive prompt {}",
                        archived_prompt_file.display()
                    )
                })?;
            }
            let archived_output_file =
                archive_report_dir.join(format!("ah-review-{reviewer}.json"));
            let status_file = run_dir.join(format!("ah-review-{reviewer}.status"));
            if let Some(name) = account_override {
                tracing::info!(
                    reviewer = %reviewer,
                    account = %name,
                    "Multi-slot fan-out: assigned account to reviewer"
                );
            }
            let mut collect_output_files = Vec::new();
            if uses_remote_review_sandbox(common) {
                collect_output_files.push(prompt_output_file.clone());
                if let Some(patch_file) = &remote_patch_file {
                    collect_output_files.push(
                        patch_file
                            .strip_prefix(&workspace.exec_path)
                            .unwrap_or(patch_file)
                            .to_path_buf(),
                    );
                }
            }
            let launch = build_launcher_args_with_account(
                common,
                &prompt_file,
                &workspace.exec_path,
                reviewer_launcher_working_copy(common, working_copy),
                &collect_output_files,
                account_override,
            )?;
            let mut recording_env =
                review_recording_daemon_reviewer_env_for_reviewer_with_workspace_provider(
                    run_dir,
                    reviewer,
                    Some(workspace.provider.as_str()),
                )?;
            if let Some(projection) = credential_projection.as_ref() {
                projection.append_to_env(&mut recording_env);
            }
            let command = build_review_shell_command(
                &launch,
                common.agent,
                &workspace.exec_path,
                &output_file,
                &status_file,
                repo_root,
                &recording_env,
            )?;
            Ok(ParallelReviewerRun {
                reviewer: reviewer.clone(),
                workspace: workspace.clone(),
                prompt_file,
                archived_prompt_file,
                output_file,
                archived_output_file,
                remote_patch_file,
                status_file,
                agent: common.agent,
                args: launch,
                command,
                recording_env,
                credential_projection: None,
            })
        })();
        match rest {
            Ok(mut plan) => {
                plan.credential_projection =
                    credential_projection.map(|projection| projection.persist());
                plans.push(plan);
            }
            Err(error) => {
                // Recorded as a plan so the caller's cleanup releases the
                // workspace this reviewer was given; its projection drops here.
                plans.push(ParallelReviewerRun {
                    reviewer: reviewer.clone(),
                    status_file: run_dir.join(format!("ah-review-{reviewer}.status")),
                    workspace,
                    prompt_file: PathBuf::new(),
                    archived_prompt_file: PathBuf::new(),
                    output_file: PathBuf::new(),
                    archived_output_file: PathBuf::new(),
                    remote_patch_file: None,
                    agent: common.agent,
                    args: Vec::new(),
                    command: String::new(),
                    recording_env: Vec::new(),
                    credential_projection: None,
                });
                return Err(error);
            }
        }
    }
    Ok(())
}

fn release_projections<'a>(roots: impl Iterator<Item = &'a Path>) -> Vec<String> {
    let mut failures = Vec::new();
    for root in roots {
        if let Err(error) = release_review_credential_projection(root) {
            tracing::warn!("{error:#}");
            failures.push(format!("{error:#}"));
        }
    }
    failures
}

// ---------------------------------------------------------------------------
// setup, progress
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct PlansInput {
    plans: Vec<ParallelReviewerRun>,
}

/// Claim the run directory for the process that owns the run, and put the
/// reviewers' workspaces on the report.
///
/// Claimed before the first reviewer is launched, so that anything else
/// pointed at the run directory — `ah review cleanup`, the `cleanup-orphans`
/// sweep — can tell a running review from its leftovers and leave its
/// reviewers' workspaces alone. The owner is the loop's own process: it is the
/// one that holds the run's resources until it tears them down.
fn op_setup(args: &ReviewStepArgs) -> anyhow::Result<Value> {
    let input: PlansInput = read_input()?;
    let run_dir = args.run_dir()?;
    let run_id = args.run_id()?;
    let owner = args.owner_pid.context("--owner-pid is required for setup")?;
    crate::detach::write_owner_marker_for_process(run_dir, owner)?;
    if let Err(error) = reports_dir().and_then(|dir| {
        start_report(
            &dir,
            &run_id,
            "review",
            "reviewers",
            &input.plans.iter().map(|plan| plan.reviewer.clone()).collect::<Vec<_>>(),
            &review_workspaces(&input.plans),
            &review_artifact_coordinate_paths(run_dir),
        )
        .map(|_| ())
    }) {
        tracing::warn!("could not start the run's session report: {error:#}");
    }
    if args.common.print_prompts {
        for plan in &input.plans {
            let prompt = std::fs::read_to_string(&plan.prompt_file)
                .with_context(|| format!("failed to read prompt {}", plan.prompt_file.display()))?;
            println!("\n--- BEGIN {} PROMPT ---\n", plan.reviewer);
            println!("{prompt}");
            println!("\n--- END {} PROMPT ---\n", plan.reviewer);
        }
    }
    Ok(json!({}))
}

/// One reviewer's schema-gate spend, as the loop counts it.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AttemptInput {
    child: String,
    attempts: usize,
    nudges_sent: usize,
    budget: usize,
}

impl AttemptInput {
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

/// The run's phases as the loop resolved them: each `pending`, `succeeded` or
/// `failed`. A phase the loop does not mention is pending.
fn progress_from(phases: &BTreeMap<String, String>) -> anyhow::Result<ReviewRunProgress> {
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

fn record_progress(
    run_id: &str,
    progress: &ReviewRunProgress,
    attempts: &[crate::session_report::ReportAttempts],
) {
    if let Err(error) = reports_dir().and_then(|dir| {
        record_report_progress(
            &dir,
            run_id,
            &ReportProgress {
                phase: progress.phase_name(),
                disposition: progress.disposition().map(ReviewDisposition::as_str),
                attempts,
                failure: None,
            },
        )
        .map(|_| ())
    }) {
        tracing::debug!("could not record the run's phase on its report: {error:#}");
    }
}

#[derive(Deserialize)]
struct ProgressInput {
    #[serde(default)]
    phases: BTreeMap<String, String>,
    #[serde(default)]
    attempts: Vec<AttemptInput>,
}

/// Put the phase a live run is in, and what it has retried so far, on the
/// report a caller reads. Best-effort, like every write to the report store.
fn op_progress(args: &ReviewStepArgs) -> anyhow::Result<Value> {
    let input: ProgressInput = read_input()?;
    if args.common.dry_run {
        return Ok(json!({}));
    }
    let progress = progress_from(&input.phases)?;
    let attempts: Vec<_> = input.attempts.iter().map(AttemptInput::to_report).collect();
    record_progress(&args.run_id()?, &progress, &attempts);
    Ok(json!({ "phase": progress.phase_name() }))
}

// ---------------------------------------------------------------------------
// launch, panes, check, nudge, accept
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct PlanInput {
    plan: ParallelReviewerRun,
}

/// Run one reviewer once.
async fn op_launch(args: &ReviewStepArgs) -> anyhow::Result<Value> {
    let input: PlanInput = read_input()?;
    let console = args.console.unwrap_or(ReviewerConsole::Inherit);
    let status = launch_reviewer_once(&input.plan, console).await?;
    Ok(json!({
        "success": status.success(),
        "statusCode": status.status_code(),
        "displayCode": status.display_code(),
        "sessionTerminated": status.session_termination_status().is_some(),
        "reportExists": input.plan.output_file.exists(),
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PanesInput {
    plans: Vec<ParallelReviewerRun>,
    repo_root: PathBuf,
}

/// Launch reviewers in one multiplexer window, one pane each. The panes write
/// the reviewers' status files; the loop polls them.
fn op_panes(args: &ReviewStepArgs) -> anyhow::Result<Value> {
    let input: PanesInput = read_input()?;
    let mux = build_review_multiplexer(args.common.multiplexer.as_ref())?;
    launch_parallel_review_panes(
        mux.as_ref(),
        args.run_dir()?,
        &input.repo_root,
        &input.plans,
    )?;
    Ok(json!({}))
}

/// Read and judge one reviewer's report.
fn op_check() -> anyhow::Result<Value> {
    let input: PlanInput = read_input()?;
    Ok(match check_reviewer_report(&input.plan) {
        Ok(_) => json!({ "valid": true }),
        Err(error) => json!({ "valid": false, "error": error }),
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NudgeInput {
    plan: ParallelReviewerRun,
    attempt: usize,
    errors: String,
}

/// Deliver one nudge and wait for the reviewer's next turn.
async fn op_nudge() -> anyhow::Result<Value> {
    let input: NudgeInput = read_input()?;
    deliver_reviewer_nudge(&input.plan, input.attempt.max(1), &input.errors).await?;
    Ok(json!({}))
}

/// The final gate on one reviewer's report.
fn op_accept(args: &ReviewStepArgs) -> anyhow::Result<Value> {
    let input: PlanInput = read_input()?;
    let prepared = matches!(args.shape, Some(PlanShape::Prepared));
    let report = accept_reviewer_report(&input.plan, prepared)?;
    Ok(json!({
        "passing": report.is_passing(),
        "verdict": report.verdict,
        "blockingIssues": report.blocking_issues.len(),
        "outputFile": input.plan.output_file,
    }))
}

// ---------------------------------------------------------------------------
// session, slow
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum SessionEvent {
    /// The reviewer's agent has exited; its resources are still held.
    WorkEnded,
    /// The reviewer is over, with an outcome (an in-place reviewer, which
    /// holds no resources of its own).
    Finished,
}

#[derive(Deserialize)]
struct SessionInput {
    event: SessionEvent,
    reviewers: Vec<String>,
    #[serde(default)]
    outcome: Option<String>,
}

fn outcome_from(text: &str) -> anyhow::Result<TerminalOutcome> {
    Ok(match text {
        "succeeded" => TerminalOutcome::Succeeded,
        "failed" => TerminalOutcome::Failed,
        "cancelled" => TerminalOutcome::Cancelled,
        other => anyhow::bail!("unknown outcome {other:?}"),
    })
}

fn outcome_name(outcome: TerminalOutcome) -> &'static str {
    match outcome {
        TerminalOutcome::Succeeded => "succeeded",
        TerminalOutcome::Failed => "failed",
        TerminalOutcome::Cancelled => "cancelled",
    }
}

/// Move reviewer session rows.
async fn op_session(args: &ReviewStepArgs) -> anyhow::Result<Value> {
    let input: SessionInput = read_input()?;
    if args.common.dry_run {
        return Ok(json!({}));
    }
    let Some(sessions) = RunSessions::open(&args.run_id()?).await else {
        return Ok(json!({}));
    };
    for reviewer in &input.reviewers {
        match input.event {
            SessionEvent::WorkEnded => sessions.reviewer_work_ended(reviewer).await,
            SessionEvent::Finished => {
                let outcome = outcome_from(
                    input.outcome.as_deref().context("a finished reviewer needs an outcome")?,
                )?;
                sessions.finish_reviewer(reviewer, outcome).await;
            }
        }
    }
    Ok(json!({}))
}

/// Publish `session.slow` for the run when its threshold has passed. The loop
/// calls this on the poll interval `begin` reported; the queue coalesces a
/// standing condition into one line.
async fn op_slow(args: &ReviewStepArgs) -> anyhow::Result<Value> {
    let run_id = args.run_id()?;
    let repo_root = git_repo_root()?;
    let threshold = slow_threshold_for(
        "review",
        Some(&repo_root),
        args.common.slow_threshold.as_deref(),
    );
    let sessions = RunSessions::open(&run_id).await;
    if let Some(channel) = ProgressChannel::attach(sessions.as_ref().map(RunSessions::run_id)).await
    {
        channel.note_slow("review", &run_id, args.elapsed(), threshold).await;
    }
    Ok(json!({}))
}

// ---------------------------------------------------------------------------
// merge, complete
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MergeInput {
    plans: Vec<ParallelReviewerRun>,
    repo_root: PathBuf,
}

/// The coordinator merge.
///
/// `--loop` reaches here as the operator spelled it, and decides only who
/// settles a conflict between two reviewers: `rigid` stops and hands it over,
/// `smart`/`agentic` launch the resolver at that one point. A clean merge
/// launches nothing in any mode. The checkout's position is captured before
/// anything moves, for the completion step.
async fn op_merge(args: &ReviewStepArgs, ah_lib: &AhLib) -> anyhow::Result<Value> {
    let input: MergeInput = read_input()?;
    let run_dir = args.run_dir()?;
    let common = &args.common;
    let loop_mode = common.loop_mode;
    let review_ah_lib = review_ah_lib_for_repo(ah_lib, &input.repo_root);
    let original_head = capture_original_head(&input.repo_root);
    let resolver_agent = ReviewLauncherConflictResolver { common };
    let resolver_loop = if super::conflict::review_loop_resolves_conflicts(loop_mode) {
        match review_ah_lib.load_path(REVIEW_CONFLICT_TEMPLATE_PATH) {
            Ok(template) => Some(ReviewConflictLoop {
                mode: loop_mode,
                agent: &resolver_agent,
                template,
                artifact_dir: run_dir.to_path_buf(),
                check_override: common.resolution_check.clone(),
                sides: review_conflict_sides(&input.plans),
            }),
            Err(error) => {
                // Degrading to `rigid` rather than failing the run: the
                // reviewers have finished and their commits are collected, and a
                // missing template is a broken `--ah-lib` base. Said out loud,
                // because a mode that silently stopped being the mode the caller
                // asked for is the defect this axis exists to make visible.
                eprintln!(
                    "--loop {} could not load {REVIEW_CONFLICT_TEMPLATE_PATH} from ah-lib \
                     ({error}); this run behaves as --loop rigid and a reviewer conflict will \
                     be handed to you.",
                    loop_mode.as_str()
                );
                None
            }
        }
    } else {
        None
    };
    let outcome = merge_review_branches_from_plans(
        &input.repo_root,
        run_dir,
        &input.plans,
        common.merge_policy,
        resolver_loop.as_ref(),
    )
    .await?;
    Ok(json!({
        "outcome": outcome,
        "failureMessage": review_merge_failure_message(&outcome, &input.repo_root),
        "originalHead": original_head,
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CompleteInput {
    repo_root: PathBuf,
    /// The merge step's outcome, or `None` when the merge failed.
    merge: Option<ReviewMergeOutcome>,
    #[serde(default)]
    merge_error: Option<String>,
    original_head: Option<OriginalHead>,
    start_head: Option<String>,
}

/// `--merge-policy on-pass` lands the coordinator branch on the invoking
/// branch; `--push-policy on-pass` then pushes it. `manual` is a no-op.
async fn op_complete(args: &ReviewStepArgs) -> anyhow::Result<Value> {
    let input: CompleteInput = read_input()?;
    let merge_result = match (input.merge, input.merge_error) {
        (Some(outcome), _) => Ok(outcome),
        (None, Some(error)) => Err(anyhow::anyhow!("{error}")),
        (None, None) => Ok(ReviewMergeOutcome::NothingToMerge),
    };
    apply_review_completion_policy(
        &input.repo_root,
        &merge_result,
        input.original_head.as_ref(),
        input.start_head.as_deref(),
        args.common.merge_policy,
        args.common.push_policy,
    )
    .await?;
    Ok(json!({}))
}

// ---------------------------------------------------------------------------
// harvest, teardown, finish, settle
// ---------------------------------------------------------------------------

/// One reviewer's verdict, as it travels between `harvest` and `finish`.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct VerdictRecord {
    id: String,
    outcome: String,
    narrative: Option<String>,
}

/// Harvest every reviewer's verdict and its own words out of its workspace,
/// **before** the teardown destroys it, and record that every reviewer's work
/// has ended.
///
/// The verdict is derived from structured facts — the wrapper's exit status
/// and the report's `verdict` / `blocking_issues` — never from prose. The
/// session-row move is a backstop: a reviewer that never ran (its preparation
/// failed, or an interrupt abandoned its chunk) says the one true thing about
/// it, that its work has ended, and a row that already has a verdict is never
/// demoted.
async fn op_harvest(args: &ReviewStepArgs) -> anyhow::Result<Value> {
    let input: PlansInput = read_input()?;
    let verdicts: Vec<VerdictRecord> = review_worker_verdicts(&input.plans)
        .into_iter()
        .map(|verdict| VerdictRecord {
            outcome: outcome_name(verdict.outcome).to_string(),
            id: verdict.id,
            narrative: verdict.narrative,
        })
        .collect();
    if !args.common.dry_run {
        if let Some(sessions) = RunSessions::open(&args.run_id()?).await {
            for plan in &input.plans {
                sessions.reviewer_work_ended(&plan.reviewer).await;
            }
        }
    }
    Ok(json!({ "verdicts": verdicts }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TeardownInput {
    plans: Vec<ParallelReviewerRun>,
    repo_root: PathBuf,
}

/// The run's own teardown. The loop has finished its reviewer phase, so the run
/// is over and this is entitled to treat it as finished; any reviewer still in
/// a pane is stopped before anything is released, and `--keep` promotes every
/// workspace to a resource that survives this process instead.
async fn op_teardown(args: &ReviewStepArgs) -> anyhow::Result<Value> {
    let input: TeardownInput = read_input()?;
    cleanup_review_run_resources(
        &review_cleanup_targets_from_plans(&input.plans),
        &input.repo_root,
        args.run_dir()?,
        &ReviewRunLifetime::Finished,
        args.keep,
        false,
    )
    .await?;
    Ok(json!({}))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FinishInput {
    reviewers: Vec<String>,
    #[serde(default)]
    workspaces: BTreeMap<String, PathBuf>,
    verdicts: Vec<VerdictRecord>,
    phases: BTreeMap<String, String>,
    #[serde(default)]
    unexplained_reviewer_failure: bool,
    children_released: bool,
    #[serde(default)]
    attempts: Vec<AttemptInput>,
    #[serde(default)]
    loop_resolution: Option<String>,
}

/// The run's terminal state, written everywhere a caller reads it.
///
/// Children before parents on both axes (`specs/Task-Resource-Management.md`
/// §6): each reviewer's row carries its outcome only if its resources were
/// released, then the report is finished — after the teardown, so a finished
/// report always carries the run's resource disposition — then one
/// `session.finished` is published, then the parent's row is written, left
/// non-terminal when a child's workspace is still held or a phase is still
/// pending. The outcome is the conjunction of the reviewers' verdicts and of
/// every phase the loop resolved, so a run whose reviewers all passed and whose
/// merge did not cannot report success.
async fn op_finish(args: &ReviewStepArgs) -> anyhow::Result<Value> {
    let input: FinishInput = read_input()?;
    let run_dir = args.run_dir()?;
    let run_id = args.run_id()?;
    let sessions = RunSessions::open(&run_id).await;
    if let Some(sessions) = sessions.as_ref() {
        sessions.remember_reviewers(&input.reviewers);
    }

    let mut fan_out = FanOutParent::new(&run_id, "review", "reviewers");
    for reviewer in &input.reviewers {
        fan_out.child_started(reviewer);
    }
    for verdict in &input.verdicts {
        fan_out.child_finished(
            verdict.id.clone(),
            outcome_from(&verdict.outcome)?,
            verdict.narrative.clone(),
        );
    }
    let reaping = fan_out.release_children(|child| {
        if input.children_released {
            Ok(())
        } else {
            Err(format!("{child}'s workspace could not be released"))
        }
    });
    let mut progress = progress_from(&input.phases)?;
    progress.dispose(if !reaping.all_released() {
        ReviewDisposition::Held
    } else if args.keep {
        ReviewDisposition::Kept
    } else {
        ReviewDisposition::Released
    });
    if let Some(sessions) = sessions.as_ref() {
        for (child, state) in fan_out
            .children()
            .iter()
            .map(|(id, child)| (id.clone(), child.session_status()))
            .collect::<Vec<_>>()
        {
            sessions.set_reviewer_state(&child, state).await;
        }
    }

    let elapsed = args.elapsed();
    let run_so_far = fan_out.finished_run(elapsed).unwrap_or_else(|| {
        FinishedRun::session(&run_id, "review", TerminalOutcome::Failed, elapsed)
    });
    let finished_run =
        run_so_far.with_run_steps(progress.run_steps(input.unexplained_reviewer_failure));
    let attempts: Vec<_> = input.attempts.iter().map(AttemptInput::to_report).collect();
    match reports_dir().and_then(|dir| {
        finish_report_with_progress(
            &dir,
            &finished_run,
            &input.workspaces,
            &review_artifact_coordinate_paths(run_dir),
            Some(args.common.loop_mode.as_str()),
            input.loop_resolution.as_deref(),
            &ReportProgress {
                phase: None,
                disposition: progress.disposition().map(ReviewDisposition::as_str),
                attempts: &attempts,
                failure: None,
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
    // One event for the run, never one per reviewer, and only now that the run
    // is over.
    if let Some(channel) = ProgressChannel::attach(sessions.as_ref().map(RunSessions::run_id)).await
    {
        channel.publish_finished(&finished_run).await;
    }
    if let Some(sessions) = sessions.as_ref() {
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
    // Written before the first reviewer launched; removed once the run has
    // finished with its resources, so a later `ah review cleanup` sees a
    // finished run rather than waiting on a process that has gone.
    crate::detach::remove_owner_marker(run_dir);
    Ok(json!({
        "outcome": outcome_name(finished_run.outcome),
        "disposition": progress.disposition().map(ReviewDisposition::as_str),
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SettleInput {
    failed: bool,
    /// The run's reviewers, whose rows are settled before the parent's.
    #[serde(default)]
    reviewers: Vec<String>,
    #[serde(default)]
    attempts: Vec<AttemptInput>,
}

/// The terminal state of a run that did not reach `finish`: an in-place run,
/// which allocates no per-reviewer resources, or a run that failed before its
/// reviewers' resources existed.
///
/// The report is finished only while it still reads `running`, so the detailed
/// report a run assembled is never overwritten with a bare outcome; and the
/// retry counts survive this path too, because a run that died early is a run
/// whose caller has nothing but this report.
async fn op_settle(args: &ReviewStepArgs) -> anyhow::Result<Value> {
    let input: SettleInput = read_input()?;
    if args.common.dry_run {
        return Ok(json!({}));
    }
    let run_dir = args.run_dir()?;
    let run_id = args.run_id()?;
    let outcome = if input.failed {
        TerminalOutcome::Failed
    } else {
        TerminalOutcome::Succeeded
    };
    let sessions = RunSessions::open(&run_id).await;
    if let Some(sessions) = sessions.as_ref() {
        sessions.remember_reviewers(&input.reviewers);
    }
    if let Ok(dir) = reports_dir() {
        if matches!(load_report(&dir, &run_id), Ok(report) if report.is_running()) {
            let mut finished = FinishedRun::session(&run_id, "review", outcome, args.elapsed());
            if input.failed {
                finished = finished.with_run_steps(vec![RunStep::failed("review setup")]);
            }
            let attempts: Vec<_> = input.attempts.iter().map(AttemptInput::to_report).collect();
            if let Err(report_error) = finish_report_with_progress(
                &dir,
                &finished,
                &BTreeMap::new(),
                &review_artifact_coordinate_paths(run_dir),
                None,
                None,
                &ReportProgress {
                    phase: None,
                    disposition: None,
                    attempts: &attempts,
                    failure: None,
                },
            ) {
                tracing::warn!(
                    "could not finish the report of a run that never reported: {report_error:#}"
                );
            }
            if let Some(channel) =
                ProgressChannel::attach(sessions.as_ref().map(RunSessions::run_id)).await
            {
                channel.publish_finished(&finished).await;
            }
        }
    }
    if let Some(sessions) = sessions.as_ref() {
        sessions.finish_run(outcome, true).await;
    }
    Ok(json!({ "outcome": outcome_name(outcome) }))
}

// ---------------------------------------------------------------------------
// daemon-stop, release
// ---------------------------------------------------------------------------

/// Stop the private recording daemon `start` brought up, scrub the credentials
/// projected into its home and remove its runtime files, keeping the
/// recordings.
fn op_daemon_stop(args: &ReviewStepArgs) -> anyhow::Result<Value> {
    let run_dir = args.run_dir()?;
    let pid = args.daemon_pid.context("--daemon-pid is required for daemon-stop")?;
    let mut guard = ReviewRecordingDaemonGuard::for_teardown(run_dir, args.common.agent, pid)?;
    guard.cleanup()?;
    Ok(json!({}))
}

#[derive(Deserialize)]
struct ReleaseInput {
    projections: Vec<PathBuf>,
}

/// Remove reviewers' credential projections once nothing can relaunch them.
fn op_release() -> anyhow::Result<Value> {
    let input: ReleaseInput = read_input()?;
    let failures = release_projections(input.projections.iter().map(PathBuf::as_path));
    anyhow::ensure!(failures.is_empty(), "{}", failures.join("; "));
    Ok(json!({}))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The phase vocabulary the loop speaks is the report's own: every phase
    /// name parses, an unknown one is refused, and a phase the loop leaves out
    /// stays pending — so a loop that forgot a phase reads as a run that is
    /// not finished, never as one that is.
    #[test]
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
            progress.outcome().is_none(),
            "a pending phase keeps the run open"
        );

        phases.insert("dispatch".to_string(), "succeeded".to_string());
        assert!(
            progress_from(&phases).is_err(),
            "an unknown phase is refused"
        );
    }
}
