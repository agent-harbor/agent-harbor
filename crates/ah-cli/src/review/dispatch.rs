// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hand-off from `ah review changes|codebase` to the ah-lib loop.
//!
//! This is what `ah implement`'s `run_via_engine` is for `ah implement`: the
//! flags are normalised into one argument vector and the run is handed to the
//! workflow engine as a daemon-backed workflow task
//! (`ExecArgs::for_workflow("review")`), whose router
//! (`ah-lib/workflows/review.ts`) hands the terminal to the shipped
//! `ah-lib/dist/loops/review-fan-out.js` — or to the project's own
//! `loops/review-fan-out.mjs` when this dispatcher allowed one
//! (`--project-loop`, see "Whose code runs" below). The loop is an SDK
//! consumer: every reviewer is a session the daemon launches, in a workspace
//! the daemon provisions, exactly as `ah implement`'s reviewers are.
//!
//! What happens here rather than in the loop is what a loop cannot be trusted
//! with, or cannot do before it exists:
//!
//! - **Refusals that cost nothing** — unknown reviewers, `--jobs 0`, execution
//!   selectors the sandbox would drop, a completion policy the working copy
//!   cannot honour, `--loop program`, an empty changeset — before a run
//!   directory, a session or a daemon exists.
//! - **The launch envelope.** The operator's launcher flags — the sandbox and
//!   its allowances, home isolation, web access, the starting point, and the
//!   account each reviewer is assigned — are declared on the workflow task
//!   ([`launch_envelope`]); the daemon applies them to every reviewer and the
//!   loop cannot widen them.
//! - **The run's identity** ([`super::run::ReviewRun`]): its session, its
//!   reviewers' rows, its report and its `session.finished`, registered before
//!   the loop starts and settled when it exits.
//! - **Foreground or detached**, by the shared resolver
//!   (`crate::detach::detach_requested` with
//!   `crate::common_agent_flags::DETACH_REVIEW`). A detached launch registers
//!   the run so the id it prints resolves, then re-runs this dispatch in a
//!   detached child pinned to that run directory.
//!
//! Every flag `ah review` accepts reaches the loop — [`forward_common_flags`]
//! is round-trip tested against the clap definition, so a flag added to
//! `ReviewCommonArgs` and forgotten here fails a test rather than being
//! silently dropped.
//!
//! ## Whose code runs
//!
//! Handing the run to a JavaScript loop made `ah review` a command that runs
//! code, and the repository it reviews is untrusted input — reviewing a branch
//! someone else pushed is what the command is for. Two doors that are open for
//! the other workflows are therefore shut here, and the decision is made in
//! this file rather than by the router, because a decision about whether to
//! trust a script cannot be delegated to a script:
//!
//! - **A project loop runs only with the operator's say-so**
//!   ([`project_review_loop`]). `loops/review-fan-out.mjs` in the overlay named
//!   on the command line (`--ah-lib-overlay`) is the operator's own; one in an
//!   overlay the operator's own configuration named (a repository's files
//!   never name one) runs only when [`TRUST_PROJECT_LOOP_ENV`] is set and is
//!   refused otherwise — never skipped in silence, which would run the review
//!   under a policy nobody chose. The repository's own `.ah/ah-lib-overlay` is
//!   not used at all unless it is the overlay named on the command line: its
//!   prompts and its loop are left out, and the screen says so
//!   ([`super::invocation::unnamed_repository_overlay`]). The loop the
//!   decision resolves to is handed to the router as `--project-loop`; the
//!   router looks nowhere else.
//! - **The shipped loop is never looked up in the reviewed tree.**
//!   No workflow's scripts come from the tree it runs in: they come from
//!   `--ah-lib`, the packaged ah-lib, or the checkout this binary was built
//!   from (`specs/Graph-Workflows.md` § "Which scripts run"). `ah review`
//!   also refuses a relative script path on its command line
//!   (`ExecArgs::without_repository_scripts`), which would name a file of the
//!   reviewed branch.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_lib_loader::AhLib;
use ah_notification_routing::{FinishedRun, RunStep, TerminalOutcome, spawn_announcement};
use ah_rest_api_contract::{SubSessionLaunchEnvelope, SubSessionLaunchSlot, SubSessionSupervisor};
use anyhow::Context as _;
use clap::ValueEnum;
use serde_json::json;

use super::conflict::validate_review_loop_mode;
use super::invocation::{
    home_isolation_arg, launcher_for_agent, resolve_per_reviewer_accounts, resolve_reviewers,
    review_artifact_coordinate_paths, review_artifact_coordinates, review_launcher_sandbox_kind,
    review_repo_policy, review_run_dir, review_uses_multiplexer, starting_point_arg,
    uses_remote_review_sandbox, validate_review_configuration, validate_reviewers,
};
use super::run::{ReviewRun, RunChannel};
use super::subject::{ReviewSubject, git_repo_root, review_subject};
use super::{ReviewCommonArgs, ReviewSubjectKind};
use crate::session_progress::{ProgressChannel, slow_threshold_for};
use crate::session_report::{finish_report_with_loop, reports_dir};

/// The workflow `ah exec` runs for `ah review changes|codebase`.
pub(crate) const REVIEW_WORKFLOW: &str = "review";

/// Consent to run a project review loop that the operator did not name on the
/// command line: one from an overlay their own configuration named. `1` or
/// `true`.
///
/// The non-interactive consent `AH_BRANCH_TRUST_REPO_HOOKS` is for repository
/// `[branch]` hooks, for the same reason: it is arbitrary code from the
/// workspace, run on the host.
pub const TRUST_PROJECT_LOOP_ENV: &str = "AH_REVIEW_TRUST_PROJECT_LOOP";

/// The file names a project's own review loop has under `loops/` in an ah-lib
/// overlay, in the order they are looked for.
pub(crate) const PROJECT_REVIEW_LOOP_NAMES: [&str; 2] = ["review-fan-out.mjs", "review-fan-out.js"];

/// Whether [`TRUST_PROJECT_LOOP_ENV`] grants consent.
fn project_loop_consent_granted() -> bool {
    std::env::var(TRUST_PROJECT_LOOP_ENV)
        .map(|value| value.trim() == "1" || value.trim().eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

/// The project review loop this run may hand the terminal to, if any.
///
/// `overlay` is the overlay prompts resolve through (named on the command line
/// or in the operator's own configuration), and
/// `named_on_command_line` whether the operator typed it on this command line.
/// A loop found there runs when the operator named the overlay or `consent` was
/// given; otherwise the run is refused before anything else happens, naming the
/// file and both ways to run it. See the module docs, "Whose code runs".
pub(crate) fn project_review_loop(
    overlay: Option<&Path>,
    named_on_command_line: bool,
    consent: bool,
) -> anyhow::Result<Option<PathBuf>> {
    let Some(overlay) = overlay else {
        return Ok(None);
    };
    let Some(found) = PROJECT_REVIEW_LOOP_NAMES
        .iter()
        .map(|name| overlay.join("loops").join(name))
        .find(|candidate| candidate.is_file())
    else {
        return Ok(None);
    };
    let found = std::fs::canonicalize(&found).unwrap_or(found);
    if named_on_command_line || consent {
        return Ok(Some(found));
    }
    anyhow::bail!(
        "{} would replace `ah review`'s loop with code from an ah-lib overlay you did not name \
         on the command line ({}). A review loop runs on this host outside any sandbox, so one \
         you did not name is not run unasked. To run it, name the \
         overlay with `--ah-lib-overlay {}` or set {TRUST_PROJECT_LOOP_ENV}=1; to review with \
         the shipped loop, remove the file or point --ah-lib-overlay elsewhere.",
        found.display(),
        overlay.display(),
        overlay.display(),
    )
}

/// One `ah review changes|codebase` invocation, as parsed.
#[derive(Clone, Debug)]
pub(crate) struct ReviewRequest {
    pub(crate) mode: ReviewSubjectKind,
    pub(crate) target: Option<String>,
    pub(crate) paths: Vec<PathBuf>,
    pub(crate) common: ReviewCommonArgs,
}

/// The loop exited non-zero after reporting its own failure.
///
/// The loop prints the run's error itself — the same sentence the run's report
/// carries — so the command must exit with the loop's status without adding a
/// second, less specific "script failed" line under it. `main` maps this to
/// the process exit code.
#[derive(Debug)]
pub struct LoopExit {
    /// The status the loop exited with.
    pub code: i32,
}

impl std::fmt::Display for LoopExit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the review loop exited with status {}", self.code)
    }
}

impl std::error::Error for LoopExit {}

/// What the invocation resolved to before anything exists: the reviewers, the
/// subject, and the launcher facts the loop's policy reads.
struct Resolved {
    repo_root: PathBuf,
    review_ah_lib: AhLib,
    project_loop: Option<PathBuf>,
    reviewers: Vec<String>,
    subject: ReviewSubject,
}

/// Refuse everything that can be refused for nothing, and resolve the rest.
///
/// Every refusal here precedes the run directory, the run's session, the
/// daemon and any reviewer — a refused configuration must cost nothing.
/// `Ok(None)` is a `changes` review with nothing to review.
fn resolve(
    request: &ReviewRequest,
    ah_lib: &AhLib,
    command_line: &super::CommandLineAhLib,
) -> anyhow::Result<Option<Resolved>> {
    // review.md § "WHAT A RUN REPORTS ABOUT ITSELF": a subject checkout Git
    // cannot open is refused before the run exists. `git rev-parse` alone
    // cannot tell: with a dangling `.git` link it answers with whatever
    // repository encloses the checkout, and the review would run on that.
    let cwd = std::env::current_dir()
        .and_then(|cwd| cwd.canonicalize())
        .context("failed to resolve the review's working directory")?;
    ah_core::repository_isolation::usable_worktree(&cwd)
        .context("refusing to review this checkout")?;
    let repo_root = git_repo_root()?;
    // Only the overlay the person named: the reviewed repository's own
    // `.ah/ah-lib-overlay` is reported, not used (`specs/CLI/review.md`
    // § "PROMPT TEMPLATE AND PROJECT INSTRUCTION RULES").
    if let Some(line) = super::invocation::unnamed_repository_overlay(ah_lib, &repo_root) {
        eprintln!("{line}");
    }
    let review_ah_lib = ah_lib.clone();
    // Decided before anything else — before a detached launch registers a
    // session, and before a dry run renders a prompt — so a refusal costs
    // nothing and leaves nothing behind.
    let project_loop = project_review_loop(
        review_ah_lib.overlay_path(),
        command_line.overlay.is_some(),
        project_loop_consent_granted(),
    )?;
    let common = &request.common;
    let reviewers = resolve_reviewers(common);
    validate_reviewers(&reviewers)?;
    validate_review_configuration(common)?;
    validate_review_loop_mode(common.loop_mode)?;
    let launcher = launcher_for_agent(common.agent)?;
    // `--account` as `ah accounts list` prints it (`<agent>:<name>`) or bare,
    // checked against the agent every reviewer's launcher runs (`ah codex
    // --cloud` for a cloud variant runs codex), here, before a detached
    // launch registers a session: each reviewer's launcher would otherwise
    // refuse a label of another agent's account on its own, after the review
    // was under way.
    if let Some(account) = &common.account {
        let launched = launcher.subcommand.parse().unwrap_or(common.agent);
        crate::agent::account_resolution::launch_account_name(account, launched)?;
    }
    let subject = review_subject(request.mode, request.target.as_deref(), &request.paths)?;
    if subject.is_empty_changeset() {
        return Ok(None);
    }
    Ok(Some(Resolved {
        repo_root,
        review_ah_lib,
        project_loop,
        reviewers,
        subject,
    }))
}

/// Run `request` through the ah-lib loop, in this process or a detached child.
pub(crate) async fn run(
    request: ReviewRequest,
    ah_lib: &AhLib,
    config: &crate::config::Config,
    command_line: &super::CommandLineAhLib,
) -> anyhow::Result<()> {
    let Some(resolved) = resolve(&request, ah_lib, command_line)? else {
        println!("No changes to review.");
        return Ok(());
    };
    let common = &request.common;
    if !common.dry_run
        && crate::detach::detach_requested(
            &crate::common_agent_flags::DETACH_REVIEW,
            common.detach,
            Some(&resolved.repo_root),
        )
    {
        return launch_detached(&request, &resolved, config).await;
    }

    let run_dir = review_run_dir(common, &resolved.repo_root);
    std::fs::create_dir_all(&run_dir)
        .with_context(|| format!("failed to create review output dir {}", run_dir.display()))?;
    let run_id = super::invocation::review_run_id(&run_dir).to_string();
    let envelope = launch_envelope(
        request.mode,
        common,
        &resolved.reviewers,
        &run_id,
        &resolved.repo_root,
    )
    .await?;
    let channel = RunChannel::new()?;

    let args = engine_args(
        &request,
        &resolved.repo_root,
        &resolved.review_ah_lib,
        resolved.project_loop.as_deref(),
        &channel.plan_file(),
    );
    // The loop's own scripts come from the operator's `--ah-lib`, the packaged
    // ah-lib, or this build's checkout — never from a configuration file's
    // `[ah-lib] path` or the reviewed tree (module docs, "Whose code runs").
    let script_ah_lib = AhLib::new(command_line.base.clone(), None);

    if common.dry_run {
        // A dry run prints the plan, launches nothing and registers nothing,
        // so it needs no daemon — the same exemption `ah implement --dry-run`
        // has.
        write_run_plan(
            &channel, &request, &resolved, &run_dir, &run_id, &envelope, None,
        )?;
        let outcome = crate::exec_cmd::ExecArgs::without_daemon(REVIEW_WORKFLOW, args)
            .without_repository_scripts()
            .run(&resolved.repo_root, config, &script_ah_lib)
            .await;
        return loop_exit(outcome);
    }

    // The run's identity exists before the loop does, so the id printed below
    // resolves from the moment it is printed and a loop that dies still leaves
    // a settled run — registered only once the daemon it will be a task on is
    // up (`start_the_runs_daemon`).
    start_the_runs_daemon(config).await?;
    let run = std::sync::Arc::new(
        ReviewRun::begin(
            &run_dir,
            &resolved.subject.summary,
            &resolved.repo_root,
            common.agent,
            &resolved.reviewers,
            value_name(&common.loop_mode).as_str(),
        )
        .await,
    );
    write_run_plan(
        &channel,
        &request,
        &resolved,
        &run_dir,
        &run_id,
        &envelope,
        Some(run.as_ref()),
    )?;

    // What a supervising reader is told, per
    // `specs/Agent-Notification-Channel.md` § "What the start command says":
    // the id, the one command that turns the run into an answer, and —
    // conditionally — the notification.
    println!(
        "{}",
        spawn_announcement(
            "review",
            &run_id,
            &format!("{} reviewer(s)", resolved.reviewers.len()),
            &review_artifact_coordinates(&run_dir, 1),
            common.verbose,
        )
    );
    println!();

    // The run belongs to this process until it settles it: `ah review cleanup`
    // and the orphan sweep leave a live run's workspaces alone, and the loop —
    // this process's descendant — may tear them down itself.
    if let Err(error) = crate::detach::write_owner_marker_for_process(&run_dir, std::process::id())
    {
        tracing::warn!("could not claim the review run directory: {error:#}");
    }
    let threshold = slow_threshold_for(
        "review",
        Some(&resolved.repo_root),
        common.slow_threshold.as_deref(),
    );
    let (done, done_rx) = tokio::sync::oneshot::channel();
    let follower = {
        let run = std::sync::Arc::clone(&run);
        let events = channel.events_file();
        tokio::spawn(async move { run.follow(&events, threshold, done_rx).await })
    };
    let outcome = crate::exec_cmd::ExecArgs::for_workflow(REVIEW_WORKFLOW, args)
        .with_sub_session_launch(envelope)
        .with_daemon_from_this_build()
        .without_repository_scripts()
        .run(&resolved.repo_root, config, &script_ah_lib)
        .await;
    let _ = done.send(());
    let events = follower.await.unwrap_or_default();
    run.settle_from(&events).await;
    loop_exit(outcome)
}

/// Start the daemon the run will be a task on — from this build, whatever an
/// ambient `AH_BIN` names — BEFORE the run registers its session rows.
///
/// A daemon's startup sweep marks every `running` row it finds `stopped`, on
/// the reasoning that a fresh daemon owns no live session
/// (`rest_cli::ensure_local_daemon_started`). A run that registered first and
/// let the engine start the daemon afterwards had its own row and every
/// reviewer's swept to `stopped` the moment the hand-off began, and a
/// supervising agent polling the fan-out saw a finished run with nothing done.
/// A run aimed at a remote server starts nothing here.
async fn start_the_runs_daemon(config: &crate::config::Config) -> anyhow::Result<()> {
    crate::rest_cli::RestTargetArgs::default()
        .client_or_start_local_daemon_from_this_build(config)
        .await
        .map(|_| ())
}

/// The command's result once the loop has exited: the loop's own status when it
/// reported its own failure (it printed the run's error already), the engine's
/// error otherwise.
fn loop_exit(outcome: anyhow::Result<()>) -> anyhow::Result<()> {
    match outcome {
        Err(error) => match error.downcast_ref::<crate::exec_cmd::WorkflowScriptFailed>() {
            Some(failed) if failed.is_handed_off_loop() => Err(LoopExit {
                code: failed.code.unwrap_or(1),
            }
            .into()),
            _ => Err(error),
        },
        Ok(()) => Ok(()),
    }
}

/// The launch envelope every reviewer session runs with — the operator's
/// launcher flags, declared on the workflow task so the daemon applies them
/// (`ah_rest_api_contract::SubSessionLaunchEnvelope`).
///
/// Each reviewer is a slot named after it, carrying the account
/// `--account`/`--accounts-strategy` assigned it (the per-reviewer fan-out
/// across accounts) and, for a VM or devcontainer reviewer, the files its
/// launcher hands back. The loop names a reviewer's slot when it spawns it; it
/// can name no other flag.
///
/// The reviewers read `repo_root`, so their accounts are confined to the
/// repository LLM policy of its governed repositories (`RAR-AREQ4`).
pub(crate) async fn launch_envelope(
    mode: ReviewSubjectKind,
    common: &ReviewCommonArgs,
    reviewers: &[String],
    run_id: &str,
    repo_root: &std::path::Path,
) -> anyhow::Result<SubSessionLaunchEnvelope> {
    let repo_policy = review_repo_policy(repo_root).await?;
    let accounts =
        resolve_per_reviewer_accounts(mode, common, reviewers, repo_policy.as_ref()).await?;
    launch_envelope_with_accounts(common, reviewers, &accounts, run_id)
}

/// [`launch_envelope`] once each reviewer's account is known (`accounts[i]` is
/// `reviewers[i]`'s): everything about the envelope that is not reading the
/// operator's credential registry.
pub(crate) fn launch_envelope_with_accounts(
    common: &ReviewCommonArgs,
    reviewers: &[String],
    accounts: &[Option<String>],
    run_id: &str,
) -> anyhow::Result<SubSessionLaunchEnvelope> {
    let launcher = launcher_for_agent(common.agent)?;
    let remote = uses_remote_review_sandbox(common);
    let slots = reviewers
        .iter()
        .enumerate()
        .map(|(index, reviewer)| {
            let mut collect_output_files = Vec::new();
            if remote {
                // Where the loop tells a remote reviewer to write its report
                // and patch, relative to the checkout it is launched in
                // (`ah-lib/loops/review-fan-out.ts`, `buildPlans`).
                let dir = format!("target/ah-review/{run_id}");
                collect_output_files.push(format!("{dir}/ah-review-{reviewer}.json"));
                collect_output_files.push(format!("{dir}/ah-review-{reviewer}.patch"));
            }
            // The operator's `--account` is named, and every reviewer's
            // launcher binds it as such. An account the fan-out planned is an
            // implicit choice made before any reviewer starts, while the loop
            // starts them in waves (`runBounded`), so it travels as a hint:
            // each reviewer's launcher takes it only if, at its own bind, the
            // account is still below its concurrency bound and not refused by
            // the admission gate (`specs/Credentials-Management.md`
            // § Five-hour admission, "Every binding path").
            let planned = accounts.get(index).cloned().flatten();
            let (account, account_hint) = match &common.account {
                Some(_) => (planned, None),
                None => (None, planned),
            };
            (
                reviewer.clone(),
                SubSessionLaunchSlot {
                    account,
                    account_hint,
                    collect_output_files,
                },
            )
        })
        .collect();
    // Validated before any reviewer is planned (`validate_review_execution_target`).
    let sandbox_kind = review_launcher_sandbox_kind(common)?;
    let envelope = SubSessionLaunchEnvelope {
        sandbox: sandbox_kind != ah_domain_types::sandbox::SandboxKind::Disabled,
        sandbox_type: matches!(
            sandbox_kind,
            ah_domain_types::sandbox::SandboxKind::Vm
                | ah_domain_types::sandbox::SandboxKind::Devcontainer
        )
        .then(|| sandbox_kind.as_str().to_string()),
        allow_network: super::invocation::effective_review_allow_network(common),
        allow_containers: common.allow_containers,
        allow_vms: common.allow_vms,
        allow_kvm: common.allow_kvm,
        vm_orchestrator: (common.vm_orchestrator != "auto").then(|| common.vm_orchestrator.clone()),
        vm_guest_os: (common.vm_guest_os != "auto").then(|| common.vm_guest_os.clone()),
        vm_name: common.vm_name.clone(),
        starting_point: common.starting_point.as_ref().map(starting_point_arg),
        home_isolation: Some(home_isolation_arg(common.home_isolation).to_string()),
        web: common.web,
        launcher_flags: launcher.extra_args.iter().map(|flag| (*flag).to_string()).collect(),
        account: common.account.clone(),
        slots,
        supervisor: review_supervisor(),
    };
    envelope
        .validate()
        .map_err(|error| anyhow::anyhow!("the review's launch envelope is invalid: {error}"))?;
    Ok(envelope)
}

/// The agent supervising this run, as every reviewer's launcher must hand it
/// on: the supervisor channel this process would give a child it launched
/// itself (`session_progress::supervisor_channel_env_for_children`). Resolved
/// here because the daemon that launches the reviewers cannot see it — it was
/// started by whoever started it first. A channel the envelope would refuse is
/// dropped with a warning rather than failing the run: a reviewer that cannot
/// reach its supervisor still reviews, and says so when it tries.
fn review_supervisor() -> Option<SubSessionSupervisor> {
    let channel = crate::session_progress::supervisor_channel_env_for_children();
    let session_id = channel
        .iter()
        .find(|(key, _)| key == crate::session_progress::ENV_NOTIFY_SESSION_ID)
        .map(|(_, value)| value.clone())?;
    let database = channel
        .iter()
        .find(|(key, _)| key == crate::session_progress::ENV_SUPERVISOR_DAEMON_DB_PATH)
        .map(|(_, value)| value.clone());
    let supervisor = SubSessionSupervisor {
        session_id,
        database,
    };
    let probe = SubSessionLaunchEnvelope {
        supervisor: Some(supervisor.clone()),
        ..SubSessionLaunchEnvelope::default()
    };
    match probe.validate() {
        Ok(()) => Some(supervisor),
        Err(error) => {
            tracing::warn!("the reviewers will not be told who supervises this run: {error}");
            None
        }
    }
}

/// The command line the daemon will run for `reviewer`, minus its prompt — the
/// one a dry run prints. Rendered from the same envelope the daemon applies
/// (`SubSessionLaunchEnvelope::launcher_args`), with the executor's sandbox
/// sentinel spelled the way an operator would read it.
fn launch_display(
    common: &ReviewCommonArgs,
    envelope: &SubSessionLaunchEnvelope,
    reviewer: &str,
) -> anyhow::Result<String> {
    let launcher = launcher_for_agent(common.agent)?;
    let mut args = vec![
        "ah".to_string(),
        launcher.subcommand.to_string(),
        "--non-interactive".to_string(),
    ];
    // The envelope renders the sandbox selection (`--no-sandbox` when the
    // review resolved to no sandbox), so it is not repeated here.
    if let Some(model) = &common.model {
        args.extend(["--model".to_string(), model.clone()]);
    }
    let rendered = envelope
        .launcher_args(Some(reviewer))
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    args.extend(rendered.into_iter().filter(|arg| arg != "__enable_sandbox"));
    Ok(args
        .iter()
        .map(|arg| super::invocation::display_arg(arg))
        .collect::<Vec<_>>()
        .join(" "))
}

/// The agent every reviewer session runs, as the SDK names one: the operator's
/// `--agent`, with `--model` when one was given.
fn reviewer_agent(common: &ReviewCommonArgs) -> serde_json::Value {
    let software = value_name(&super::invocation::effective_review_launcher_agent(
        common.agent,
    ));
    match &common.model {
        Some(model) => json!({ "agent": software, "model": model }),
        None => json!(software),
    }
}

/// Write the run plan the loop reads once (`ReviewRunPlan` in
/// `ah-lib/loops/review-fan-out.ts`).
fn write_run_plan(
    channel: &RunChannel,
    request: &ReviewRequest,
    resolved: &Resolved,
    run_dir: &Path,
    run_id: &str,
    envelope: &SubSessionLaunchEnvelope,
    run: Option<&ReviewRun>,
) -> anyhow::Result<()> {
    let common = &request.common;
    let launcher = launcher_for_agent(common.agent)?;
    let mut launch_display_map = serde_json::Map::new();
    for reviewer in &resolved.reviewers {
        launch_display_map.insert(
            reviewer.clone(),
            json!(launch_display(common, envelope, reviewer)?),
        );
    }
    let reviewer_sessions: serde_json::Map<String, serde_json::Value> = match run {
        Some(run) => resolved
            .reviewers
            .iter()
            .map(|reviewer| (reviewer.clone(), json!(run.reviewer_session_id(reviewer))))
            .collect(),
        None => serde_json::Map::new(),
    };
    let prompt_dir = common.prompt_dir.clone().unwrap_or_else(|| run_dir.join("prompts"));
    let plan = json!({
        "runId": run_id,
        "runDir": run_dir,
        "repoRoot": resolved.repo_root,
        "reviewers": resolved.reviewers,
        "subject": {
            "kind": request.mode.as_str(),
            "summary": resolved.subject.summary,
            "fileList": resolved.subject.file_list,
            "diff": resolved.subject.diff,
        },
        "agent": reviewer_agent(common),
        "launcher": {
            "subcommand": launcher.subcommand,
            "maxDefaultConcurrent": launcher.max_default_concurrent,
        },
        "launchDisplay": launch_display_map,
        "remoteSandbox": uses_remote_review_sandbox(common),
        "usesMultiplexer": review_uses_multiplexer(std::io::IsTerminal::is_terminal(&std::io::stdout())),
        "promptDir": prompt_dir,
        "reviewerSessions": reviewer_sessions,
        "eventsFile": run.map(|_| channel.events_file()),
    });
    let rendered = serde_json::to_vec_pretty(&plan).context("serialize the review run plan")?;
    super::invocation::write_owner_only_file(&channel.plan_file(), rendered)
        .context("write the review run plan")
}

/// The `ah exec review` argument vector for `request`.
///
/// `<mode> --repo-root=<root> [--ah-lib-base=…] [--ah-lib-overlay=…]
/// [--project-loop=…] --run-plan=<file> [--target=…] [--path=…]… <every
/// ReviewCommonArgs flag>`. The ah-lib roots travel because the loop resolves
/// prompts through the operator's `--ah-lib` / `--ah-lib-overlay`.
/// `--project-loop` is present only when [`project_review_loop`] allowed one.
pub(crate) fn engine_args(
    request: &ReviewRequest,
    repo_root: &Path,
    ah_lib: &AhLib,
    project_loop: Option<&Path>,
    run_plan: &Path,
) -> Vec<String> {
    let mut args = vec![
        request.mode.as_str().to_string(),
        format!("--repo-root={}", repo_root.display()),
    ];
    if let Some(base) = ah_lib.base_path() {
        let base = std::path::absolute(base).unwrap_or_else(|_| base.to_path_buf());
        args.push(format!("--ah-lib-base={}", base.display()));
    }
    if let Some(overlay) = ah_lib.overlay_path() {
        // Absolute, as the person typed it: the loop takes its prompts from
        // it and counts no relative path.
        let overlay = std::path::absolute(overlay).unwrap_or_else(|_| overlay.to_path_buf());
        args.push(format!("--ah-lib-overlay={}", overlay.display()));
    }
    if let Some(project_loop) = project_loop {
        args.push(format!("--project-loop={}", project_loop.display()));
    }
    args.push(format!("--run-plan={}", run_plan.display()));
    args.extend(subject_flags(request));
    args.extend(forward_common_flags(&request.common));
    args
}

/// `--target` and `--path`, the subject half of an invocation.
pub(crate) fn subject_flags(request: &ReviewRequest) -> Vec<String> {
    let mut args = Vec::new();
    if let Some(target) = &request.target {
        args.push(format!("--target={target}"));
    }
    for path in &request.paths {
        args.push(format!("--path={}", path.display()));
    }
    args
}

/// The clap spelling of a value-enum value.
fn value_name<T: ValueEnum>(value: &T) -> String {
    value
        .to_possible_value()
        .map(|possible| possible.get_name().to_string())
        .unwrap_or_default()
}

/// Every `ReviewCommonArgs` field as the flag that sets it.
///
/// Defaults are forwarded explicitly where clap would supply them, so a step
/// parses the value this invocation resolved — `--agent` in particular, whose
/// default comes from `AH_AGENT`.
pub(crate) fn forward_common_flags(common: &ReviewCommonArgs) -> Vec<String> {
    let mut args = Vec::new();
    let mut flag = |name: &str, enabled: bool| {
        if enabled {
            args.push(format!("--{name}"));
        }
    };
    flag("security", common.security);
    flag("security-suite", common.security_suite);
    flag("security-auth", common.security_auth);
    flag("security-access-control", common.security_access_control);
    flag(
        "security-execution-boundaries",
        common.security_execution_boundaries,
    );
    flag("security-injection", common.security_injection);
    flag("security-secrets", common.security_secrets);
    flag("security-lifecycle", common.security_lifecycle);
    flag("test-integrity", common.test_integrity);
    flag("goal-adherence", common.goal_adherence);
    flag("dependency-hygiene", common.dependency_hygiene);
    flag("architecture", common.architecture);
    flag("duplication", common.duplication);
    flag("performance", common.performance);
    flag("concurrency", common.concurrency);
    flag("idioms", common.idioms);
    flag("compatibility", common.compatibility);
    flag("corner-cases", common.corner_cases);
    flag("accessibility", common.accessibility);
    flag("no-sandbox", common.no_sandbox);
    flag("web", common.web);
    flag("keep-workspaces", common.keep_workspaces);
    flag("print-prompts", common.print_prompts);
    flag("dry-run", common.dry_run);
    flag("verbose", common.verbose);
    flag("detach", common.detach.detach);
    flag("no-detach", common.detach.no_detach);

    if let Some(reviewers) = &common.reviewers {
        args.push(format!("--reviewers={}", reviewers.join(",")));
    }
    for focus in &common.focus {
        args.push(format!("--focus={focus}"));
    }
    args.push(format!("--agent={}", value_name(&common.agent)));
    if let Some(model) = &common.model {
        args.push(format!("--model={model}"));
    }
    if let Some(account) = &common.account {
        args.push(format!("--account={account}"));
    }
    if let Some(strategy) = common.accounts_strategy {
        let spelled = serde_json::to_value(strategy)
            .ok()
            .and_then(|value| value.as_str().map(str::to_string))
            .unwrap_or_default();
        args.push(format!("--accounts-strategy={spelled}"));
    }
    args.push(format!("--sandbox-type={}", common.sandbox_type));
    if let Some(value) = common.allow_network {
        args.push(format!("--allow-network={value}"));
    }
    if let Some(value) = common.allow_containers {
        args.push(format!("--allow-containers={value}"));
    }
    if let Some(value) = common.allow_vms {
        args.push(format!("--allow-vms={value}"));
    }
    if let Some(value) = common.allow_kvm {
        args.push(format!("--allow-kvm={value}"));
    }
    args.push(format!("--vm-orchestrator={}", common.vm_orchestrator));
    args.push(format!("--vm-guest-os={}", common.vm_guest_os));
    if let Some(vm_name) = &common.vm_name {
        args.push(format!("--vm-name={vm_name}"));
    }
    if let Some(starting_point) = &common.starting_point {
        args.push(format!(
            "--starting-point={}",
            starting_point_arg(starting_point)
        ));
    }
    if let Some(jobs) = common.jobs {
        args.push(format!("--jobs={jobs}"));
    }
    args.push(format!(
        "--merge-policy={}",
        value_name(&common.merge_policy)
    ));
    args.push(format!("--push-policy={}", value_name(&common.push_policy)));
    if let Some(multiplexer) = &common.multiplexer {
        args.push(format!("--multiplexer={}", value_name(multiplexer)));
    }
    if let Some(working_copy) = &common.working_copy {
        args.push(format!("--working-copy={}", value_name(working_copy)));
    }
    args.push(format!(
        "--fs-snapshots={}",
        value_name(&common.fs_snapshots)
    ));
    args.push(format!(
        "--home-isolation={}",
        home_isolation_arg(common.home_isolation)
    ));
    if let Some(output_dir) = &common.output_dir {
        args.push(format!("--output-dir={}", output_dir.display()));
    }
    if let Some(prompt_dir) = &common.prompt_dir {
        args.push(format!("--prompt-dir={}", prompt_dir.display()));
    }
    args.push(format!("--loop={}", value_name(&common.loop_mode)));
    if let Some(check) = &common.resolution_check {
        args.push(format!("--resolution-check={check}"));
    }
    if let Some(threshold) = &common.slow_threshold {
        args.push(format!("--slow-threshold={threshold}"));
    }
    args
}

/// Spawn the run in a detached child and print its coordinates.
///
/// Everything this does before returning is what makes the id it prints
/// usable: the session is registered and its reviewers with it, the stored
/// report already answers `ah session report <id>` ([`ReviewRun::begin`]), and
/// the run directory is claimed for the child so no sweeper can release its
/// workspaces. The child re-runs this dispatch pinned to the same run
/// directory. See `crate::detach` for the owner/lifetime argument.
async fn launch_detached(
    request: &ReviewRequest,
    resolved: &Resolved,
    config: &crate::config::Config,
) -> anyhow::Result<()> {
    let common = &request.common;
    let run_dir = review_run_dir(common, &resolved.repo_root);
    std::fs::create_dir_all(&run_dir)
        .with_context(|| format!("failed to create review output dir {}", run_dir.display()))?;
    start_the_runs_daemon(config).await?;
    let run = ReviewRun::begin(
        &run_dir,
        &resolved.subject.summary,
        &resolved.repo_root,
        common.agent,
        &resolved.reviewers,
        value_name(&common.loop_mode).as_str(),
    )
    .await;
    let run_dir = run.run_dir.as_path();
    let run_id = run.run_id.as_str();
    let run_sessions = run.sessions.as_ref();
    let artifacts = review_artifact_coordinate_paths(run_dir);

    // Settling this run, used by every path below that does not hand it to a
    // live child. ONE implementation, because there are two such paths — a
    // handoff that fails and a child that dies inside the liveness grace — and
    // they must leave the same state. The children WERE registered, and on these
    // paths none of them ever ran; `finish_run` settles them as `cancelled`
    // before it marks the parent.
    let settle_failed_launch = |outcome: TerminalOutcome| {
        let artifacts = artifacts.clone();
        async move {
            let finished = FinishedRun::session(run_id, "review", outcome, Duration::ZERO)
                .with_run_steps(vec![RunStep::failed("detached launch")]);
            if let Err(error) = reports_dir().and_then(|dir| {
                finish_report_with_loop(
                    &dir,
                    &finished,
                    &std::collections::BTreeMap::new(),
                    &artifacts,
                    None,
                    None,
                )
                .map(|_| ())
            }) {
                tracing::warn!("could not finish the failed detached run's report: {error:#}");
            }
            if let Some(channel) =
                ProgressChannel::attach(run_sessions.map(crate::run_sessions::RunSessions::run_id))
                    .await
            {
                channel.publish_finished(&finished).await;
            }
            if let Some(sessions) = run_sessions {
                sessions.finish_run(outcome, true).await;
            }
        }
    };

    // The handoff, and the ONE early return between registering this run's
    // children and settling them: `hand_off_to_a_detached_child` runs the
    // settler on every failing path of its own, so the `?` is an early return
    // that HAS settled.
    let outcome = crate::detach::hand_off_to_a_detached_child(
        crate::detach::DetachHandoff {
            run_dir,
            child_env: vec![(
                OsString::from(crate::detach::DETACHED_RUN_DIR_ENV),
                run_dir.as_os_str().to_os_string(),
            )],
            grace: crate::detach::DETACHED_CHILD_GRACE,
        },
        &settle_failed_launch,
    )
    .await?;

    match outcome {
        crate::detach::DetachedRunOutcome::Running(launch) => {
            if let Some(sessions) = run_sessions {
                sessions.record_owner_pid(launch.child_pid).await;
            }
            // A detached child's stdout is its log file, so it never lays its
            // reviewers out in multiplexer panes: the coordinates say so by
            // describing a one-at-a-time view of the run.
            println!(
                "{}",
                spawn_announcement(
                    "review",
                    run_id,
                    &format!("{} reviewer(s)", run.reviewers.len()),
                    &review_artifact_coordinates(run_dir, 1),
                    request.common.verbose,
                )
            );
            println!("{}", launch.diagnostic_line());
            Ok(())
        }
        crate::detach::DetachedRunOutcome::DiedImmediately {
            launch,
            status,
            log_tail,
        } => {
            // The one orphan this launch could otherwise create: a child that
            // never ran, an id that was printed, and a supervising agent waiting
            // for a `session.finished` that nothing will publish. Publish it
            // here instead, and fail.
            settle_failed_launch(TerminalOutcome::Failed).await;
            anyhow::bail!(
                "the detached review run exited immediately with status {} before it could \
                 start; its output is in {}{}",
                status
                    .code()
                    .map(|code| code.to_string())
                    .unwrap_or_else(|| "signal".to_string()),
                launch.log_path.display(),
                if log_tail.is_empty() {
                    String::new()
                } else {
                    format!(":\n{log_tail}")
                }
            )
        }
    }
}

/// Re-parse `args` as `ah review codebase` flags, for the round-trip tests.
#[cfg(test)]
pub(crate) fn reparse(args: &[String]) -> anyhow::Result<ReviewCommonArgs> {
    use anyhow::Context as _;
    use clap::Parser as _;
    #[derive(clap::Parser)]
    struct Probe {
        #[command(flatten)]
        common: ReviewCommonArgs,
    }
    let probe =
        Probe::try_parse_from(std::iter::once("probe".to_string()).chain(args.iter().cloned()))
            .context("re-parse the forwarded flags")?;
    Ok(probe.common)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A flag that reached `ah review` must reach the loop and every step it
    /// runs. The comparison is on the whole parsed struct, so a field added to
    /// `ReviewCommonArgs` and not forwarded fails here.
    #[test]
    #[serial_test::parallel(env)]
    fn every_review_flag_survives_the_hand_off_to_the_loop() {
        let argv: Vec<String> = [
            "--reviewers=security,idioms",
            "--focus=auth boundaries",
            "--focus=second focus",
            "--security",
            "--security-suite",
            "--security-auth",
            "--security-access-control",
            "--security-execution-boundaries",
            "--security-injection",
            "--security-secrets",
            "--security-lifecycle",
            "--test-integrity",
            "--goal-adherence",
            "--dependency-hygiene",
            "--architecture",
            "--duplication",
            "--performance",
            "--concurrency",
            "--idioms",
            "--compatibility",
            "--corner-cases",
            "--accessibility",
            "--agent=codex",
            "--model=o5",
            "--account=work",
            "--accounts-strategy=round-robin",
            "--no-sandbox",
            "--sandbox-type=vm",
            "--allow-network=false",
            "--allow-containers=true",
            "--allow-vms=true",
            "--allow-kvm=false",
            "--vm-orchestrator=lima",
            "--vm-guest-os=linux",
            "--vm-name=builder",
            "--starting-point=clean",
            "--web",
            "--jobs=3",
            "--merge-policy=on-pass",
            "--push-policy=on-pass",
            "--multiplexer=tmux",
            "--working-copy=cow-overlay",
            "--fs-snapshots=zfs",
            "--home-isolation=host",
            "--output-dir=/tmp/run",
            "--prompt-dir=/tmp/prompts",
            "--keep-workspaces",
            "--print-prompts",
            "--dry-run",
            "--verbose",
            "--loop=rigid",
            "--resolution-check=just check",
            "--slow-threshold=2h",
            "--no-detach",
        ]
        .iter()
        .map(|arg| (*arg).to_string())
        .collect();
        let parsed = reparse(&argv).expect("the fully populated invocation parses");
        let forwarded = forward_common_flags(&parsed);
        let reparsed = reparse(&forwarded).expect("the forwarded flags parse");
        assert_eq!(
            format!("{parsed:?}"),
            format!("{reparsed:?}"),
            "forwarding changed the invocation: {forwarded:?}"
        );
    }

    fn overlay_with_loop(name: &str) -> tempfile::TempDir {
        let overlay = tempfile::TempDir::new().expect("create an overlay");
        std::fs::create_dir_all(overlay.path().join("loops")).expect("create loops/");
        std::fs::write(
            overlay.path().join("loops").join(name),
            "export default () => 0;\n",
        )
        .expect("write a project loop");
        overlay
    }

    /// A project loop the operator named — or consented to — is handed to the
    /// router, `.mjs` before `.js`; an overlay without one, or no overlay, is
    /// the shipped loop.
    #[test]
    #[serial_test::parallel(env)]
    fn a_project_loop_runs_when_the_operator_named_or_trusted_its_overlay() {
        let overlay = overlay_with_loop("review-fan-out.mjs");
        std::fs::write(
            overlay.path().join("loops/review-fan-out.js"),
            "export default () => 1;\n",
        )
        .expect("write the second spelling");
        let expected = std::fs::canonicalize(overlay.path().join("loops/review-fan-out.mjs"))
            .expect("canonical path");
        for (named, consent) in [(true, false), (false, true), (true, true)] {
            assert_eq!(
                project_review_loop(Some(overlay.path()), named, consent)
                    .expect("an allowed project loop is not refused"),
                Some(expected.clone()),
                "named={named} consent={consent}"
            );
        }
        let js_only = overlay_with_loop("review-fan-out.js");
        assert!(
            project_review_loop(Some(js_only.path()), true, false)
                .expect("allowed")
                .is_some_and(|path| path.ends_with("loops/review-fan-out.js"))
        );
        let prompts_only = tempfile::TempDir::new().expect("create an overlay");
        assert_eq!(
            project_review_loop(Some(prompts_only.path()), false, false).expect("no loop"),
            None
        );
        assert_eq!(
            project_review_loop(None, false, false).expect("no overlay"),
            None
        );
    }

    /// The security property: a loop in an overlay the operator did not name on
    /// the command line, and has not said to trust, is refused,
    /// naming the file and both ways to run it, rather than run or skipped.
    #[test]
    #[serial_test::parallel(env)]
    fn an_unnamed_untrusted_project_loop_is_refused_not_run() {
        let overlay = overlay_with_loop("review-fan-out.mjs");
        let error = project_review_loop(Some(overlay.path()), false, false)
            .expect_err("an untrusted project loop must be refused");
        let message = format!("{error:#}");
        assert!(message.contains("review-fan-out.mjs"), "{message}");
        assert!(message.contains("--ah-lib-overlay"), "{message}");
        assert!(message.contains(TRUST_PROJECT_LOOP_ENV), "{message}");
    }

    /// `--project-loop` reaches the router only when one was allowed.
    #[test]
    #[serial_test::parallel(env)]
    fn the_engine_hears_of_a_project_loop_only_when_one_was_allowed() {
        let request = ReviewRequest {
            mode: ReviewSubjectKind::Codebase,
            target: None,
            paths: Vec::new(),
            common: reparse(&[]).expect("a bare invocation parses"),
        };
        let lib = AhLib::new(None, None);
        let plan = Path::new("/private/plan.json");
        let without = engine_args(&request, Path::new("/repo"), &lib, None, plan);
        assert!(!without.iter().any(|arg| arg.starts_with("--project-loop")));
        let with = engine_args(
            &request,
            Path::new("/repo"),
            &lib,
            Some(Path::new("/overlay/loops/review-fan-out.mjs")),
            plan,
        );
        assert!(with.contains(&"--project-loop=/overlay/loops/review-fan-out.mjs".to_string()));
    }

    /// The defaults round-trip too: a bare invocation must not turn into one
    /// with a flag the operator never passed.
    #[test]
    #[serial_test::parallel(env)]
    fn a_bare_invocation_survives_the_hand_off_unchanged() {
        let parsed = reparse(&[]).expect("a bare invocation parses");
        let reparsed =
            reparse(&forward_common_flags(&parsed)).expect("the forwarded defaults parse");
        assert_eq!(format!("{parsed:?}"), format!("{reparsed:?}"));
    }

    // -----------------------------------------------------------------------
    // The launch envelope: what every reviewer session is launched with
    // -----------------------------------------------------------------------
    //
    // Ports of the launcher-argument cells that pinned `ah review`'s own
    // reviewer command line before the daemon launched reviewers. The flags
    // now travel as a `SubSessionLaunchEnvelope`, and its `launcher_args` is
    // the one rendering both the daemon's executor and `--dry-run` use, so the
    // cells assert that rendering — exactly, as the originals did.

    fn envelope_for(
        argv: &[&str],
        reviewers: &[&str],
        accounts: &[Option<&str>],
    ) -> SubSessionLaunchEnvelope {
        let argv: Vec<String> = argv.iter().map(|arg| (*arg).to_string()).collect();
        let common = reparse(&argv).expect("the invocation parses");
        let reviewers: Vec<String> = reviewers.iter().map(|r| (*r).to_string()).collect();
        let accounts: Vec<Option<String>> =
            accounts.iter().map(|account| account.map(str::to_string)).collect();
        launch_envelope_with_accounts(&common, &reviewers, &accounts, "run-1")
            .expect("the envelope builds")
    }

    fn rendered(envelope: &SubSessionLaunchEnvelope, slot: &str) -> Vec<String> {
        envelope.launcher_args(Some(slot)).expect("the slot renders")
    }

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| (*arg).to_string()).collect()
    }

    /// Reviewers verify fixes against the network (crates, docs), so a
    /// sandboxed reviewer gets `--allow-network true` unless the operator said
    /// otherwise; an unsandboxed one has nothing to allow.
    #[test]
    #[serial_test::parallel(env)]
    fn launch_envelope_allows_network_by_default_for_review_agents() {
        let envelope = envelope_for(&["--agent=claude"], &["security"], &[None]);
        assert_eq!(
            rendered(&envelope, "security"),
            strings(&[
                "--home-isolation",
                "isolated",
                "__enable_sandbox",
                "--allow-network",
                "true",
            ])
        );
        let unsandboxed = envelope_for(&["--agent=claude", "--no-sandbox"], &["security"], &[None]);
        assert_eq!(
            rendered(&unsandboxed, "security"),
            strings(&["--home-isolation", "isolated", "--no-sandbox"])
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn launch_envelope_preserves_explicit_network_deny_for_review_agents() {
        let envelope = envelope_for(
            &["--agent=claude", "--allow-network=false"],
            &["security"],
            &[None],
        );
        assert_eq!(
            rendered(&envelope, "security"),
            strings(&[
                "--home-isolation",
                "isolated",
                "__enable_sandbox",
                "--allow-network",
                "false",
            ])
        );
    }

    /// Every execution-target control reaches the reviewer's launcher, and a
    /// remote (devcontainer) reviewer is told which files to hand back.
    #[test]
    #[serial_test::parallel(env)]
    fn launch_envelope_forwards_remote_sandbox_controls() {
        let envelope = envelope_for(
            &[
                "--agent=claude",
                "--sandbox-type=devcontainer",
                "--allow-network=true",
                "--allow-containers=false",
                "--allow-vms=true",
                "--allow-kvm=false",
                "--vm-orchestrator=devcontainer",
                "--vm-guest-os=linux",
                "--vm-name=ah-linux-nixos-24.11-agent-harbor",
                "--starting-point=clean",
            ],
            &["security"],
            &[None],
        );
        assert_eq!(
            rendered(&envelope, "security"),
            strings(&[
                "--home-isolation",
                "isolated",
                "__enable_sandbox",
                "--sandbox-type",
                "devcontainer",
                "--allow-network",
                "true",
                "--allow-containers",
                "false",
                "--allow-vms",
                "true",
                "--allow-kvm",
                "false",
                "--vm-orchestrator",
                "devcontainer",
                "--vm-guest-os",
                "linux",
                "--vm-name",
                "ah-linux-nixos-24.11-agent-harbor",
                "--starting-point",
                "clean",
                "--collect-output-file",
                "target/ah-review/run-1/ah-review-security.json",
                "--collect-output-file",
                "target/ah-review/run-1/ah-review-security.patch",
            ])
        );
    }

    /// No `--account`, and no account assigned to the reviewer: the launch
    /// carries no `--account` at all, leaving the choice to the launcher's own
    /// resolution. An account the fan-out assigned to one reviewer reaches
    /// that reviewer alone, as a hint its launcher re-checks at its bind
    /// (`--account-hint`), never as a named `--account`.
    #[test]
    #[serial_test::parallel(env)]
    fn launch_envelope_with_no_account_anywhere_omits_the_flag() {
        let envelope = envelope_for(
            &["--agent=claude"],
            &["security", "idioms"],
            &[None, Some("work-2")],
        );
        assert_eq!(
            rendered(&envelope, "security"),
            strings(&[
                "--home-isolation",
                "isolated",
                "__enable_sandbox",
                "--allow-network",
                "true",
            ]),
            "no account anywhere → no --account flag"
        );
        assert_eq!(
            rendered(&envelope, "idioms"),
            strings(&[
                "--home-isolation",
                "isolated",
                "--account-hint",
                "work-2",
                "__enable_sandbox",
                "--allow-network",
                "true",
            ])
        );
    }

    /// A remote reviewer's report and patch are collected from its guest, per
    /// reviewer, workspace-relative; a local reviewer collects nothing.
    #[test]
    #[serial_test::parallel(env)]
    fn launch_envelope_forwards_collected_output_files() {
        let envelope = envelope_for(
            &[
                "--agent=claude",
                "--sandbox-type=remote-vm",
                "--vm-orchestrator=qemu",
            ],
            &["security", "idioms"],
            &[None, None],
        );
        for reviewer in ["security", "idioms"] {
            assert_eq!(
                rendered(&envelope, reviewer),
                strings(&[
                    "--home-isolation",
                    "isolated",
                    "__enable_sandbox",
                    "--sandbox-type",
                    "vm",
                    "--allow-network",
                    "true",
                    "--vm-orchestrator",
                    "qemu",
                    "--collect-output-file",
                    &format!("target/ah-review/run-1/ah-review-{reviewer}.json"),
                    "--collect-output-file",
                    &format!("target/ah-review/run-1/ah-review-{reviewer}.patch"),
                ]),
                "{reviewer}"
            );
        }
        let local = envelope_for(&["--agent=claude"], &["security"], &[None]);
        assert!(
            !rendered(&local, "security").iter().any(|arg| arg == "--collect-output-file"),
            "a local reviewer has nothing to collect"
        );
    }

    /// Grok reviewers run the direct `ah grok` launcher, with the operator's
    /// model and account: `--account` pins every reviewer (no registry read),
    /// and the dry-run line is the daemon's launch.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn launch_envelope_uses_direct_grok_for_review_agents() {
        let common = reparse(&strings(&[
            "--agent=grok",
            "--model=grok-composer-2.5-fast",
            "--account=grok-work",
        ]))
        .expect("the invocation parses");
        let reviewers = strings(&["security"]);
        // A directory in no workspace: no repository LLM policy applies.
        let outside = tempfile::tempdir().expect("tempdir");
        let envelope = launch_envelope(
            ReviewSubjectKind::Codebase,
            &common,
            &reviewers,
            "run-1",
            outside.path(),
        )
        .await
        .expect("the envelope builds");
        assert_eq!(
            rendered(&envelope, "security"),
            strings(&[
                "--home-isolation",
                "isolated",
                "--account",
                "grok-work",
                "__enable_sandbox",
                "--allow-network",
                "true",
            ])
        );
        assert_eq!(
            launch_display(&common, &envelope, "security").expect("display"),
            "ah grok --non-interactive --model grok-composer-2.5-fast --home-isolation isolated \
             --account grok-work --allow-network true"
        );
        assert_eq!(
            reviewer_agent(&common),
            json!({ "agent": "grok", "model": "grok-composer-2.5-fast" })
        );
    }
}
