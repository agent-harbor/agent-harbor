// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hand-off from `ah review changes|codebase` to the ah-lib loop.
//!
//! This is what `ah implement`'s `run_via_engine` is for `ah implement`: the
//! flags are normalised into one argument vector and the run is handed to the
//! workflow engine as `ah exec review`, whose router
//! (`ah-lib/workflows/review.ts`) hands the terminal to the shipped
//! `ah-lib/dist/loops/review-fan-out.js`, which runs the project's own
//! `loops/review-fan-out.mjs` in its place when this dispatcher allowed one
//! (`--project-loop`, see "Whose code runs" below).
//!
//! Two things happen here rather than in the loop, and both are about *which
//! process runs the loop*, not about what the loop does:
//!
//! - **Foreground or detached.** The decision is the shared resolver's
//!   (`crate::detach::detach_requested` with
//!   `crate::common_agent_flags::DETACH_REVIEW`). A detached launch must print
//!   an id that already resolves, so before it hands off it runs the loop's
//!   own first step in-process — [`super::step::begin_run`], the same function
//!   `ah review step begin` runs — which validates the invocation and
//!   registers the run's session and its reviewers; the detached child then
//!   re-runs the whole invocation, loop included, pinned to that run
//!   directory, exactly as the Rust loop body's own re-exec did.
//! - **No daemon.** The loop drives `ah review step`, `ah branch` and `git`;
//!   it never reaches the orchestration SDK, so the engine runs it without
//!   opening a workflow task (`ExecArgs::without_daemon`). A review run's
//!   identity is its run directory and the session row it registers itself.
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
//!   on the command line (`--ah-lib-overlay`) is the operator's own; one in the
//!   repository's `.ah/ah-lib-overlay`, or in an overlay a configuration file
//!   named (the repository's `.agents/config.toml` included), runs only when
//!   [`TRUST_PROJECT_LOOP_ENV`] is set and is refused otherwise — never skipped
//!   in silence, which would run the review under a policy nobody chose. The
//!   loop it resolves to is handed to the router as `--project-loop`; the
//!   router looks nowhere else.
//! - **The shipped loop is never looked up in the reviewed tree**
//!   (`ExecArgs::without_repository_scripts`). The engine's other workflows
//!   prefer `<repo>/ah-lib/dist/…` to this build's own, so a checkout of Agent
//!   Harbor runs its freshly compiled loops; for `ah review` that preference
//!   would run whatever the reviewed branch put at that path. Its scripts come
//!   from `--ah-lib`, the packaged ah-lib, or the checkout this binary was built
//!   from.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_lib_loader::AhLib;
use ah_notification_routing::{FinishedRun, RunStep, TerminalOutcome, spawn_announcement};
use clap::ValueEnum;

use super::machinery::{
    git_repo_root, home_isolation_arg, review_ah_lib_for_repo, review_artifact_coordinate_paths,
    review_artifact_coordinates, starting_point_arg,
};
use super::{ReviewCommonArgs, ReviewSubjectKind};
use crate::run_sessions::RunSessions;
use crate::session_progress::ProgressChannel;
use crate::session_report::{finish_report_with_loop, reports_dir, start_report};

/// The workflow `ah exec` runs for `ah review changes|codebase`.
pub(crate) const REVIEW_WORKFLOW: &str = "review";

/// Consent to run a project review loop that the operator did not name on the
/// command line — one from the repository's `.ah/ah-lib-overlay`, or from an
/// overlay a configuration file named. `1` or `true`.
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
/// `overlay` is the overlay prompts resolve through (the operator's, a
/// configuration file's, or the repository's `.ah/ah-lib-overlay`), and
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
         on the command line ({}). A repository is untrusted input, and its review loop would \
         run on this host outside any sandbox, so it is not run unasked. To run it, name the \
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

/// Run `request` through the ah-lib loop, in this process or a detached child.
pub(crate) async fn run(
    request: ReviewRequest,
    ah_lib: &AhLib,
    config: &crate::config::Config,
    command_line: &super::CommandLineAhLib,
) -> anyhow::Result<()> {
    let repo_root = git_repo_root()?;
    // `.ah/ah-lib-overlay` is the project convention prompts already honour
    // (`specs/CLI/review.md` § "PROMPT TEMPLATE AND PROJECT INSTRUCTION RULES").
    let review_ah_lib = review_ah_lib_for_repo(ah_lib, &repo_root);
    // Decided before anything else — before a detached launch registers a
    // session, and before a dry run renders a prompt — so a refusal costs
    // nothing and leaves nothing behind.
    let project_loop = project_review_loop(
        review_ah_lib.overlay_path(),
        command_line.overlay.is_some(),
        project_loop_consent_granted(),
    )?;

    if !request.common.dry_run
        && crate::detach::detach_requested(
            &crate::common_agent_flags::DETACH_REVIEW,
            request.common.detach,
            Some(&repo_root),
        )
    {
        return launch_detached(&request).await;
    }

    let args = engine_args(
        &request,
        &repo_root,
        &review_ah_lib,
        project_loop.as_deref(),
    );
    // The loop's own scripts come from the operator's `--ah-lib`, the packaged
    // ah-lib, or this build's checkout — never from a configuration file's
    // `[ah-lib] path` or the reviewed tree (module docs, "Whose code runs").
    let script_ah_lib = AhLib::new(command_line.base.clone(), None);
    let outcome = crate::exec_cmd::ExecArgs::without_daemon(REVIEW_WORKFLOW, args)
        .without_repository_scripts()
        .run(&repo_root, config, &script_ah_lib)
        .await;
    match outcome {
        Err(error) => match error.downcast_ref::<crate::exec_cmd::WorkflowScriptFailed>() {
            // The loop printed its own error; carry its status out unchanged.
            Some(failed) if failed.is_handed_off_loop() => Err(LoopExit {
                code: failed.code.unwrap_or(1),
            }
            .into()),
            _ => Err(error),
        },
        Ok(()) => Ok(()),
    }
}

/// The `ah exec review` argument vector for `request`.
///
/// `<mode> --repo-root=<root> [--ah-lib-base=…] [--ah-lib-overlay=…]
/// [--project-loop=…] [--target=…] [--path=…]… <every ReviewCommonArgs flag>`.
/// The loop forwards the tail to every `ah review step` it runs, so each step
/// sees exactly the invocation the operator typed; the ah-lib roots travel
/// because a step is a fresh `ah` process that would otherwise resolve prompts
/// without the operator's `--ah-lib` / `--ah-lib-overlay`. `--project-loop` is
/// present only when [`project_review_loop`] allowed one.
pub(crate) fn engine_args(
    request: &ReviewRequest,
    repo_root: &Path,
    ah_lib: &AhLib,
    project_loop: Option<&Path>,
) -> Vec<String> {
    let mut args = vec![
        request.mode.as_str().to_string(),
        format!("--repo-root={}", repo_root.display()),
    ];
    if let Some(base) = ah_lib.base_path() {
        args.push(format!("--ah-lib-base={}", base.display()));
    }
    if let Some(overlay) = ah_lib.overlay_path() {
        args.push(format!("--ah-lib-overlay={}", overlay.display()));
    }
    if let Some(project_loop) = project_loop {
        args.push(format!("--project-loop={}", project_loop.display()));
    }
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
/// usable: the session is registered and its reviewers with it (by
/// [`super::step::begin_run`], the loop's own first step), the stored report
/// already answers `ah session report <id>`, and the run directory is claimed
/// for the child so no sweeper can release its workspaces. See `crate::detach`
/// for the owner/lifetime argument.
async fn launch_detached(request: &ReviewRequest) -> anyhow::Result<()> {
    let begun = super::step::begin_run(request).await?;
    let Some(begun) = begun else {
        println!("No changes to review.");
        return Ok(());
    };
    let run_dir = begun.run_dir.as_path();
    let run_id = begun.run_id.as_str();
    let run_sessions = begun.sessions.as_ref();

    // Written before the child is spawned, so the command the announcement is
    // about to advertise answers immediately rather than for the first time an
    // hour later — and, if the child dies on its first instruction, answers at
    // all.
    let artifacts = review_artifact_coordinate_paths(run_dir);
    if let Err(error) = reports_dir().and_then(|dir| {
        start_report(
            &dir,
            run_id,
            "review",
            "reviewers",
            &begun.reviewers,
            &std::collections::BTreeMap::new(),
            &artifacts,
        )
        .map(|_| ())
    }) {
        tracing::warn!("could not start the detached run's session report: {error:#}");
    }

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
                ProgressChannel::attach(run_sessions.map(RunSessions::run_id)).await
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
                    &format!("{} reviewer(s)", begun.reviewers.len()),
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
fn reparse(args: &[String]) -> anyhow::Result<ReviewCommonArgs> {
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

    /// The security property: a loop the operator neither named nor trusted —
    /// the reviewed repository's own `.ah/ah-lib-overlay/loops/…` — is refused,
    /// naming the file and both ways to run it, rather than run or skipped.
    #[test]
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
    fn the_engine_hears_of_a_project_loop_only_when_one_was_allowed() {
        let request = ReviewRequest {
            mode: ReviewSubjectKind::Codebase,
            target: None,
            paths: Vec::new(),
            common: reparse(&[]).expect("a bare invocation parses"),
        };
        let lib = AhLib::new(None, None);
        let without = engine_args(&request, Path::new("/repo"), &lib, None);
        assert!(!without.iter().any(|arg| arg.starts_with("--project-loop")));
        let with = engine_args(
            &request,
            Path::new("/repo"),
            &lib,
            Some(Path::new("/overlay/loops/review-fan-out.mjs")),
        );
        assert!(with.contains(&"--project-loop=/overlay/loops/review-fan-out.mjs".to_string()));
    }

    /// The defaults round-trip too: a bare invocation must not turn into one
    /// with a flag the operator never passed.
    #[test]
    fn a_bare_invocation_survives_the_hand_off_unchanged() {
        let parsed = reparse(&[]).expect("a bare invocation parses");
        let reparsed =
            reparse(&forward_common_flags(&parsed)).expect("the forwarded defaults parse");
        assert_eq!(format!("{parsed:?}"), format!("{reparsed:?}"));
    }
}
