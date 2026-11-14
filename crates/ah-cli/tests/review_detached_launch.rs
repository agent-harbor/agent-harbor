// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah review --detach` — inside an agent session the command spawns the run
//! and returns its coordinates instead of holding the foreground for an hour
//! (`specs/Auto-Daemonization.md` § "Choosing foreground or detached", and its
//! implementation-gap item 3, which names `ah review`).
//!
//! ## What was wrong, and what these cells are therefore about
//!
//! `IN_AGENT_SHELL` suppressed the reviewer multiplexer and nothing else, so a
//! supervising agent that ran `ah review` blocked for the whole run. Six real
//! campaign sessions were only usable by wrapping the command in `nohup`.
//!
//! Detaching moves one thing that is easy to get silently wrong and expensive
//! when it is: **who owns the run**. `review_run_lifetime` keys on the owner
//! *process* being alive, and a live run's owner holds every reviewer
//! workspace — so `ah review cleanup` and `cleanup-orphans` must refuse to
//! release them. When the launcher exits immediately, the owner is the child,
//! and if that relationship breaks an external sweeper destroys a live run's
//! workspaces. That is precisely the defect the lifetime rule was added to fix,
//! so it has a cell of its own here
//! (`an_external_cleanup_still_refuses_a_detached_runs_workspaces`) in addition
//! to the ones in `review_workspace_lifetime.rs`.
//!
//! The second thing detaching turns from an error into silence is a run that
//! never reaches a terminal state: in the foreground a setup failure is this
//! command's stderr and its exit code, with the caller standing there reading
//! them; detached, the launcher is gone and the caller has only the run's
//! report and the notification channel. Two cells cover that — one for a child
//! that cannot even start, and one for a real run that fails during setup.
//!
//! ## Two layers, and why both
//!
//! * **The seam.** `launch_detached_run` takes the program it re-execs,
//!   so a cell can hand it `/bin/sh` and exercise the real `setsid` spawn, the
//!   real owner-marker claim and the real early-death check without an
//!   hour-long review. Only one line of production behaviour is stood in for:
//!   `program = current_exe()`.
//! * **The real command.** Four cells drive the actual `ah` binary end to end,
//!   because "returns before the run finishes" and "does not detach when a
//!   person types it" are properties of the resolved decision in a real
//!   process, not of a function.
//!
//! ## No agent, no LLM, no snapshot provider
//!
//! The end-to-end cells make the run fail during **setup**: the loop the
//! run is handed — a project loop in an overlay the operator named, so trusted
//! — dies before it launches anyone. That is one member of a real class of
//! setup failures — a loop that cannot start, a missing ah-lib, an engine
//! error — and it is the class whose handling detachment changes, because it
//! happens after the run has registered itself and before it has anything to
//! report. It also stops the run before any reviewer is launched, which is
//! what keeps these cells cheap. Each cell's run gets a daemon of its own
//! (`common/private_daemon.rs`), started before the run registers itself.
//!
//! **What that leaves uncovered**, stated plainly: no cell here drives a
//! detached run that reaches its *reviewers*. Whether a fully successful
//! detached fan-out publishes the same report as the same fan-out in the
//! foreground is covered only by the fact that the child runs literally the
//! same code path with `AH_DETACHED_CHILD` set — the derivation of the
//! parent's terminal state from its children is pinned in
//! `crates/ah-notification-routing/tests/agent_session_producers.rs`, and the
//! report and notification contracts in
//! `crates/ah-cli/tests/session_report.rs`.
//!
//! ## What M4 added here
//!
//! Two cells, both about the shared helper rather than about `ah review`'s own
//! implementation. `ah review`'s `auto` is now a **parameter** it supplies to a
//! resolver twelve commands share, so "it did not adopt the pipe clause" is a
//! claim about a shared decision and needs a cell of its own with a control
//! (`test_review_auto_does_not_detach_on_a_pipe`); and the owner marker plus
//! start-time guard moved out of `review.rs` so every command's detached launch
//! uses one implementation, so "a real detached launch leaves a marker that
//! identifies its child and refuses a recycled pid" needs asserting at the
//! launch and not only at the writer
//! (`test_a_detached_child_survives_its_launcher_and_is_not_orphaned`).
//!
//! @tag review
//! @tag ah-cli
//! @tag cli
//! @tag agent-notification-channel
//! @spec specs/Auto-Daemonization.md
//! @spec specs/Agent-Notification-Channel.md

#![cfg(unix)]
#![allow(clippy::disallowed_methods)]

use ah_process_output::ReliableOutput;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

#[path = "common/private_daemon.rs"]
mod private_daemon;
use private_daemon::PrivateDaemon;

/// What the fixture's dying loop says, so a cell can tell its failure from any
/// other — and tell which process printed it.
const LOOP_DEATH: &str = "the-review-loop-died-before-launching-a-reviewer";
use std::process::Command;
use std::time::{Duration, Instant};

use ah_cli::detach::owner_marker_path;
use ah_cli::detach::{
    DETACHED_LOG_NAME, DetachedRunOutcome, DetachedRunRequest, launch_detached_run,
    owner_marker_names_a_live_process, process_start_time, write_owner_marker_for,
};
use tempfile::TempDir;

/// The organization the end-to-end cells act inside: the default tenant, which
/// is what `TenantContext::default()` writes and what a single-user deployment
/// resolves unauthenticated.
const ORG: &str = "00000000-0000-0000-0000-000000000000";

/// The session the launching process is running *inside* — the recipient of
/// every `session.finished` the run publishes. Class 2 is "progress from
/// sessions this agent spawned", so the reader is the spawner.
const PARENT_SESSION: &str = "ses_supervisor";

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

/// The real `git`, resolved once so a shim can exec it.
fn which_git() -> PathBuf {
    let output = Command::new("sh")
        .args(["-c", "command -v git"])
        .reliable_output()
        .expect("resolve git");
    assert!(output.status.success(), "git is not on PATH");
    PathBuf::from(String::from_utf8_lossy(&output.stdout).trim())
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
        .env("GIT_COMMITTER_NAME", "fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
        .reliable_output()
        .unwrap_or_else(|error| panic!("failed to run git {args:?} in {}: {error}", dir.display()));
    assert!(
        output.status.success(),
        "git {args:?} in {} failed: {}{}",
        dir.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// The caller's repository: **two** commits, because `ah review changes` with
/// no target reviews `HEAD~1..HEAD` once there is nothing staged or unstaged,
/// and a single-commit repository makes that a `fatal: ambiguous argument`
/// rather than the review these cells are about.
fn caller_repo(root: &Path) -> PathBuf {
    let repo = root.join("caller");
    std::fs::create_dir_all(&repo).expect("create the caller repo dir");
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.email", "caller@test.invalid"]);
    git(&repo, &["config", "user.name", "Caller"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    std::fs::write(repo.join("subject.txt"), "the code under review\n").expect("seed file");
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "base"]);
    std::fs::write(repo.join("subject.txt"), "the code under review, changed\n")
        .expect("change the seed file");
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "the change under review"]);
    repo
}

/// A `sh -c` child, as the launcher's re-exec stand-in.
///
/// Long-lived scripts must `exec`: a shell that forks instead leaves the real
/// worker orphaned when the test signals the pid the launcher reported, and a
/// test that leaks a process is not a test that cleaned up after itself.
fn shell(script: &str) -> (PathBuf, Vec<OsString>) {
    (
        PathBuf::from("/bin/sh"),
        vec![OsString::from("-c"), OsString::from(script)],
    )
}

// ---------------------------------------------------------------------------
// The seam: the spawn, the claim, and the early-death check
// ---------------------------------------------------------------------------

/// The launcher returns while the run is still going, and the run directory is
/// claimed for the child that is still running it.
///
/// The child here sleeps for far longer than the assertion's budget, so
/// "returned before the run finished" is a fact about the launcher rather than
/// about how fast the work happened to be.
#[tokio::test]
async fn the_launcher_returns_while_the_run_is_still_going() {
    let root = TempDir::new().expect("tempdir");
    let run_dir = root.path().join("run");
    let (program, argv) = shell("exec sleep 30");

    let started = Instant::now();
    let outcome = launch_detached_run(DetachedRunRequest {
        program,
        argv,
        run_dir: &run_dir,
        child_env: Vec::new(),
        grace: Duration::from_millis(250),
    })
    .await
    .expect("launch the detached run");
    let elapsed = started.elapsed();

    let launch = match outcome {
        DetachedRunOutcome::Running(launch) => launch,
        DetachedRunOutcome::DiedImmediately { log_tail, .. } => {
            panic!("a child that sleeps for 30s must not read as dead: {log_tail}")
        }
    };
    assert!(
        elapsed < Duration::from_secs(5),
        "the launcher must return promptly, not wait for the run: it took {elapsed:?}"
    );

    // The claim: the marker names the child, which is the process that now owns
    // every resource this run will allocate.
    let marker = owner_marker_path(&run_dir);
    let recorded = std::fs::read_to_string(&marker).expect("the run directory must be claimed");
    let pid: u32 = recorded
        .split_whitespace()
        .next()
        .and_then(|field| field.parse().ok())
        .unwrap_or_else(|| panic!("the owner marker must name a pid, got {recorded:?}"));
    assert_eq!(
        pid, launch.child_pid,
        "the marker must name the DETACHED CHILD, not the launcher that has already exited"
    );
    assert!(
        launch.log_path.ends_with(DETACHED_LOG_NAME),
        "the detached run's output has to be findable: {:?}",
        launch.log_path
    );

    kill(launch.child_pid);
    wait_for_exit(launch.child_pid);
}

/// An external `ah review cleanup` still refuses to release a detached run's
/// workspaces while it runs.
///
/// This is the cell that matters most. The lifetime rule keys on the *owner
/// process* being alive, and detaching changes who that is: the launcher exits
/// within a second, so if the claim were still keyed on the launching process
/// every detached run would read as finished the moment it started, and a
/// sweeper would destroy live reviewers' workspaces — the exact defect the rule
/// was added to fix.
///
/// The fixture is `review_workspace_lifetime.rs`'s: the run's private `ah` is a
/// recorder, so the log of what *would* have been destroyed is the ground
/// truth, with no ZFS, no daemon and no agent.
#[tokio::test]
async fn an_external_cleanup_still_refuses_a_detached_runs_workspaces() {
    let root = TempDir::new().expect("tempdir");
    let caller = caller_repo(root.path());
    let run_dir = caller.join("target").join("ah-review").join("detached-guard");
    let released_log = root.path().join("workspace-cleanup-invocations.log");
    let workspace = root.path().join("workspaces").join("security");
    std::fs::create_dir_all(&workspace).expect("create the reviewer workspace");
    let releaser = write_recorder_run_dir(&run_dir, &caller, &workspace, &released_log);

    let (program, argv) = shell("exec sleep 30");
    let outcome = launch_detached_run(DetachedRunRequest {
        program,
        argv,
        run_dir: &run_dir,
        child_env: Vec::new(),
        grace: Duration::from_millis(250),
    })
    .await
    .expect("launch the detached run");
    let launch = match outcome {
        DetachedRunOutcome::Running(launch) => launch,
        DetachedRunOutcome::DiedImmediately { log_tail, .. } => {
            panic!("the fixture's child must still be alive: {log_tail}")
        }
    };

    let home = root.path().join("home");
    std::fs::create_dir_all(&home).expect("create a private HOME");
    let cleanup = Command::new(ah_bin())
        .current_dir(&caller)
        .args(["review", "cleanup"])
        .arg(&run_dir)
        .env("HOME", &home)
        .env("AH_HOME", &home)
        .env(
            ah_cli::review::cleanup::WORKSPACE_RELEASER_TEST_ENV,
            &releaser,
        )
        .reliable_output()
        .expect("run ah review cleanup");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&cleanup.stdout),
        String::from_utf8_lossy(&cleanup.stderr)
    );
    let released = std::fs::read_to_string(&released_log).unwrap_or_default();

    assert!(
        !cleanup.status.success(),
        "releasing a DETACHED run's workspaces must be refused, loudly:\n{combined}"
    );
    assert!(
        combined.contains("still going"),
        "the refusal must say the run is still going:\n{combined}"
    );
    assert!(
        !released.contains("clone-security"),
        "the live detached run's workspace must not be released: {released:?}\n{combined}"
    );
    assert!(
        workspace.exists(),
        "and it must still be on disk:\n{combined}"
    );

    // Once the owner is gone, the same cleanup is allowed: the rule must not
    // have turned into a leak for detached runs either.
    kill(launch.child_pid);
    wait_for_exit(launch.child_pid);
    let cleanup = Command::new(ah_bin())
        .current_dir(&caller)
        .args(["review", "cleanup"])
        .arg(&run_dir)
        .env("HOME", &home)
        .env("AH_HOME", &home)
        .env(
            ah_cli::review::cleanup::WORKSPACE_RELEASER_TEST_ENV,
            &releaser,
        )
        .reliable_output()
        .expect("run ah review cleanup again");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&cleanup.stdout),
        String::from_utf8_lossy(&cleanup.stderr)
    );
    let released = std::fs::read_to_string(&released_log).unwrap_or_default();
    assert!(
        cleanup.status.success(),
        "a detached run whose owner is gone is finished:\n{combined}"
    );
    assert!(
        released.contains("clone-security"),
        "and its workspace has to be reclaimable: {released:?}\n{combined}"
    );
}

/// A child that cannot even start is reported as a failed run, not as a started
/// one — with its own output in the error, and with the run directory's claim
/// withdrawn.
///
/// Without this, the single worst outcome available to a detached launch is
/// reachable: coordinates printed for a run that never existed, and a
/// supervising agent waiting for a `session.finished` nothing will publish.
#[tokio::test]
async fn a_child_that_cannot_start_is_reported_as_a_failed_run() {
    let root = TempDir::new().expect("tempdir");
    let run_dir = root.path().join("run");
    let (program, argv) = shell("echo 'the review could not start' >&2; exit 3");

    let outcome = launch_detached_run(DetachedRunRequest {
        program,
        argv,
        run_dir: &run_dir,
        child_env: Vec::new(),
        grace: Duration::from_millis(750),
    })
    .await
    .expect("launch the detached run");

    match outcome {
        DetachedRunOutcome::Running(launch) => {
            kill(launch.child_pid);
            panic!("a child that exits immediately must not read as a started run");
        }
        DetachedRunOutcome::DiedImmediately {
            status, log_tail, ..
        } => {
            assert_eq!(status.code(), Some(3));
            assert!(
                log_tail.contains("the review could not start"),
                "the child's own words have to reach the caller: {log_tail:?}"
            );
        }
    }
    assert!(
        !owner_marker_path(&run_dir).exists(),
        "a run that never started must not leave a claim on its directory"
    );
}

// ---------------------------------------------------------------------------
// The real command
// ---------------------------------------------------------------------------

/// Inside an agent shell the real command returns **while the run is still
/// going**, prints its id, and that id is a session id whose report answers
/// immediately; the detached run then reaches a terminal state and publishes
/// one `session.finished`.
///
/// ## How "still going" is made deterministic
///
/// The child is the real `ah review`, and it fails during setup, so on an idle
/// machine it can finish faster than the launcher's liveness grace — which
/// would make this cell assert the wrong branch at random. So the fixture puts
/// a `git` shim on the child's `PATH` that sleeps before exec'ing the real git.
/// `ah review` shells out to `git` several times before it reaches the failing
/// step, so the child is reliably still going when the launcher returns, and
/// the assertion is "the child this launcher spawned is alive" rather than a
/// wall-clock guess.
///
/// The shim slows the *launcher* by the same amount, on purpose: it makes the
/// claim testable without making it about how fast anything is. What is
/// asserted is the ordering — the launcher returned, and the run had not
/// finished.
#[tokio::test]
async fn the_command_detaches_inside_an_agent_shell_and_its_id_is_a_session_id() {
    let fixture = E2eFixture::new();
    fixture.install_slow_git_shim();
    let output = fixture.review(&["--detach"], true);

    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let combined = format!("{stdout}{stderr}");
    assert!(
        output.status.success(),
        "a detached launch reports whether the run was STARTED, and it was:\n{combined}"
    );

    let run_id = fixture.run_id();
    assert!(
        stdout.contains(&format!("review {run_id} started: 1 reviewer(s)")),
        "the launch has to print the run's id:\n{combined}"
    );
    assert!(
        stdout.contains(&format!("report when finished: ah session report {run_id}")),
        "and the one command that turns it into an answer:\n{combined}"
    );
    let child_pid = detached_pid(&stdout)
        .unwrap_or_else(|| panic!("the launch has to name the detached child:\n{combined}"));
    assert!(
        process_exists(child_pid),
        "the launcher returned while the run was still going, so its child is alive:\n{combined}"
    );

    // The id answers immediately, before the run has finished anything.
    let report = fixture.ah(&["session", "report", &run_id]);
    let running = String::from_utf8_lossy(&report.stdout).to_string();
    assert!(
        report.status.success(),
        "`ah session report <id>` must answer from the run's first moment: {}",
        String::from_utf8_lossy(&report.stderr)
    );
    assert!(
        running.contains(&format!("review {run_id} running")),
        "and say the run is still going: {running}"
    );

    // Nothing below needs the run to still be going, and its settlement runs
    // `git` as well.
    fixture.end_slow_git();

    // And the detached run reaches a terminal state rather than going quiet.
    let report = fixture.wait_for_finished_report();
    assert_eq!(
        report["state"].as_str(),
        Some("finished"),
        "the detached run has to reach a terminal state: {report}"
    );
    assert_eq!(
        report["outcome"].as_str(),
        Some("failed"),
        "it failed during setup, so that is what its report must say: {report}"
    );
    // The child settles the run (its report, above) and THEN exits with its
    // error, so the diagnosis lands in the log a moment after the report says
    // `finished`: waited for, not raced.
    let log_path = fixture.run_dir.join(DETACHED_LOG_NAME);
    let deadline = Instant::now() + Duration::from_secs(30);
    let log = loop {
        let log = std::fs::read_to_string(&log_path).expect("the detached run's log");
        if log.contains(LOOP_DEATH) || Instant::now() > deadline {
            break log;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(
        log.contains(LOOP_DEATH),
        "the child's own diagnosis has to land in its log, or a detached setup \
         failure is unexplainable: {log}"
    );
    // The launcher must NOT have run the review itself.
    assert!(
        !combined.contains(LOOP_DEATH),
        "the setup failure belongs to the child, not to this process:\n{combined}"
    );

    // One `session.finished`, in the queue of the session the LAUNCHER was
    // running inside — which the child inherited through its environment.
    let events = fixture.wait_for_finished_events_in(PARENT_SESSION).await;
    assert_eq!(
        events.len(),
        1,
        "a detached run publishes exactly one session.finished: {events:?} (its own queue \
         has {:?}); the run's log:\n{log}",
        fixture.finished_events_in(&run_id).await
    );
    assert!(
        events[0].contains(&run_id),
        "and it names the run: {events:?}"
    );
    assert!(
        events[0].contains("failed"),
        "with the outcome the run actually reached: {events:?}"
    );

    // The run's own session row reaches a terminal state too, not just its
    // report: the id the caller was handed is a session id, so `ah session
    // show` has to stop saying `running` for a run that is over.
    let (status, ended_at) = fixture.wait_for_settled_run_session_row().await;
    // The row is written last (`ReviewRun::settle`), so the count above was
    // taken as soon as one event appeared: a second one would be in by now.
    let settled_events = fixture.finished_events_in(PARENT_SESSION).await;
    assert_eq!(
        settled_events.len(),
        1,
        "a settled detached run has published exactly one session.finished: {settled_events:?}"
    );
    assert_eq!(
        status, "failed",
        "the detached run's session row has to carry its outcome"
    );
    assert!(
        ended_at.is_some(),
        "and an end time, or nothing can tell it apart from a run still going"
    );

    reap_if_alive(child_pid);
}

/// A detached run with **no** enclosing session publishes its one
/// `session.finished` to its own queue, through the real command.
///
/// ## The live failure, at the boundary the other cells stop short of
///
/// issue `2026-09-30-a-run-that-is-a-session-cannot-publish-to-itself`, fixed in `d5bb1517ba`: a
/// detached three-reviewer run passed its soft threshold and published nothing
/// at all, because `ProgressChannel::attach` took its recipient from
/// `AH_SESSION_ID` and the launching shell had exported none. M5 made the run's
/// own registration the fallback recipient — but the resolver is only half of
/// that. The other half is the four production call sites each handing `attach`
/// the session their run registered, and a call site that passes `None`
/// reintroduces the defect for its own path while every resolver test stays
/// green.
///
/// `the_command_detaches_inside_an_agent_shell_and_its_id_is_a_session_id` is
/// this cell's control: the same run, the same failure, the same publishing
/// site, with `AH_SESSION_ID` set — so it pins the *winning* source and is
/// indifferent to what the call site passes. This one is the only cell in the
/// suite that is not: with nothing enclosing the run, the argument is the whole
/// of the recipient, and `attach(None)` here is a run that publishes nothing.
///
/// The event is waited for rather than read once, because the child writes its
/// report before it publishes.
///
/// @tag notifications
/// @tag agent-notification-channel
/// @tag integration
#[tokio::test]
async fn a_detached_run_outside_any_session_publishes_to_its_own_queue() {
    let fixture = E2eFixture::new();
    // The same slow `git` the control cell uses: without it the child dies
    // inside the launcher's liveness grace and the launch itself reports a
    // failure, which is a different cell's subject.
    fixture.install_slow_git_shim();
    let output = fixture.review_inside(&["--detach"], true, None);
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.status.success(),
        "a detached launch reports whether the run was STARTED, and it was:\n{combined}"
    );
    let run_id = fixture.run_id();
    // The launch returned; the run's settlement runs `git` as well.
    fixture.end_slow_git();

    // THE PREMISE, in the shape the defect was measured in: the run registered
    // a session of its own, and nothing enclosing it named a recipient.
    let report = fixture.wait_for_finished_report();
    assert_eq!(
        report["state"].as_str(),
        Some("finished"),
        "the detached run has to reach a terminal state: {report}"
    );
    let (status, _) = fixture.wait_for_settled_run_session_row().await;
    assert_eq!(
        status,
        "failed",
        "the run must have registered a session row of its own, or there is no \
         fallback recipient for this cell to be about; the run's log:\n{}",
        fixture.detached_log()
    );

    // THE CONCLUSION: the event is in the run's OWN queue.
    let to_itself = fixture.wait_for_finished_events_in(&run_id).await;
    assert_eq!(
        to_itself.len(),
        1,
        "a detached run with no enclosing session publishes exactly one \
         session.finished, to itself — publishing none is the filed defect, and is what \
         a call site that hands `attach` a `None` restores:\n{combined}"
    );
    assert!(
        to_itself[0].contains(&run_id),
        "and it names the run: {to_itself:?}"
    );
    assert!(
        to_itself[0].contains("failed"),
        "with the outcome the run actually reached: {to_itself:?}"
    );

    // And not in the queue the control cell reads, which nothing named here:
    // "it published" and "it published to the right session" are different
    // facts and this cell asserts both.
    let to_the_control_session = fixture.finished_events_in(PARENT_SESSION).await;
    assert!(
        to_the_control_session.is_empty(),
        "nothing enclosed this run, so no event may be addressed to a session the \
         invocation never named: {to_the_control_session:?}"
    );
}

/// `--no-detach` holds the foreground even inside an agent shell, and the
/// foreground behaviour is the one it has always had.
///
/// `specs/Configuration.md` requires a setting in this chain to be overridable
/// both ways; this is the "an agent that wants to block" direction. It is also
/// the regression guard for the foreground path: the run fails at the same
/// setup step, in this process, with the failure on this process's own streams
/// and in its exit code.
#[tokio::test]
async fn no_detach_holds_the_foreground_inside_an_agent_shell() {
    let fixture = E2eFixture::new();
    // The same slow `git` the detaching cell uses. Without it the child of a
    // *wrongly* detaching launcher would fail inside the liveness grace, the
    // launcher would report that immediate death instead of printing
    // coordinates, and this cell would pass with `--no-detach` ignored — which
    // is exactly the mutant it exists to catch.
    fixture.install_slow_git_shim();
    let output = fixture.review(&["--no-detach"], true);
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !output.status.success(),
        "the foreground run's exit code is the run's outcome, and this run failed:\n{combined}"
    );
    assert!(
        !combined.contains("detached: pid "),
        "it must not have detached:\n{combined}"
    );
    // The crisp discriminator, independent of which branch a detaching
    // launcher would have taken: a detached run's own output goes to a log in
    // the run directory, and a foreground run has none.
    assert!(
        !fixture.run_dir.join(DETACHED_LOG_NAME).exists(),
        "a foreground run writes no detached log:\n{combined}"
    );
    assert!(
        combined.contains(LOOP_DEATH),
        "the run happened HERE, so its setup failure is on this process's own \
         streams — which is what blocking means:\n{combined}"
    );
}

/// A person at a terminal — or any caller outside an agent shell — is
/// unaffected. `auto` is `IN_AGENT_SHELL` only, deliberately, because
/// `ah review`'s exit code is the review verdict and every piped or CI caller
/// relies on that.
#[tokio::test]
async fn a_caller_outside_an_agent_shell_keeps_the_foreground() {
    let fixture = E2eFixture::new();
    fixture.install_slow_git_shim();
    let output = fixture.review(&[], false);
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !output.status.success(),
        "today's behaviour: the run's outcome is this command's exit code:\n{combined}"
    );
    assert!(
        !combined.contains("detached: pid "),
        "nothing detached without IN_AGENT_SHELL and without a flag:\n{combined}"
    );
    assert!(
        !fixture.run_dir.join(DETACHED_LOG_NAME).exists(),
        "and no detached log was written:\n{combined}"
    );
    assert!(
        combined.contains(LOOP_DEATH),
        "and the review ran here, reporting its own failure:\n{combined}"
    );
}

/// With stdout a pipe and `IN_AGENT_SHELL` unset, `ah review` stays in the
/// foreground and its exit code is still the verdict.
///
/// ## Why this is its own cell now
///
/// M4 moved the decision onto a resolver shared by twelve commands, and `auto`
/// became a parameter those commands supply. The clause `ah review` does **not**
/// adopt is the spec's second one, "stdout is not a terminal": its exit code is
/// the review verdict — a blocking issue, a branch that failed to collect, a
/// conflicted coordinator merge — and every scripted caller, CI job and `just`
/// recipe that pipes it relies on that. A shared helper that silently adopted a
/// more eager `auto` for everyone would turn that code into "the run was
/// started", for callers who never asked and with nothing in the output to say
/// so.
///
/// ## And why it is not vacuous
///
/// `Command::output()` always gives the child a pipe, so "it did not detach on a
/// pipe" is a claim that a fixture incapable of detaching at all would also
/// satisfy. The cell therefore runs the **same invocation twice** — once bare,
/// once with `--detach` — and asserts the second one does detach. The control is
/// what makes the negative mean something: one environment, one difference, two
/// outcomes.
/// @tag ah-cli
/// @tag cli
/// @tag review
/// @spec specs/Auto-Daemonization.md
#[tokio::test]
async fn test_review_auto_does_not_detach_on_a_pipe() {
    let fixture = E2eFixture::new();
    // Without this the child of a wrongly-detaching launcher could fail inside
    // the liveness grace, the launcher would report that immediate death, and
    // the cell would pass with the eager `auto` in place.
    fixture.install_slow_git_shim();

    // `Command::output()` pipes stdout and stderr, which is the condition under
    // test, and `review()` removes `IN_AGENT_SHELL` and `AH_DETACH_AGENTS` and
    // points `--config` at an empty file — so the only layer with anything to
    // say is `auto`.
    let output = fixture.review(&[], false);
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !fixture.run_dir.join(DETACHED_LOG_NAME).exists(),
        "a detached launch writes its child's output to a log in the run directory, and a \
         foreground run has none:\n{combined}"
    );
    assert!(
        !combined.contains("detached: pid "),
        "and it prints the line every detached launch prints:\n{combined}"
    );
    assert!(
        combined.contains(LOOP_DEATH),
        "the run happened HERE, so its setup failure is on this process's own streams:\n{combined}"
    );
    assert!(
        !output.status.success(),
        "and the exit code is the run's outcome rather than `the run was started`:\n{combined}"
    );

    // The control. Same fixture, same pipe, same empty config, same unset
    // environment — one flag added — and this one detaches. So the assertions
    // above are about the resolved policy and not about a fixture that could
    // never detach.
    let detaching = E2eFixture::new();
    detaching.install_slow_git_shim();
    let control = detaching.review(&["--detach"], false);
    let control_stdout = String::from_utf8_lossy(&control.stdout).to_string();
    assert!(
        control.status.success(),
        "the control's exit code reports that the run was STARTED: {control_stdout}{}",
        String::from_utf8_lossy(&control.stderr)
    );
    let child_pid = detached_pid(&control_stdout).unwrap_or_else(|| {
        panic!("the control must detach, or the negative above proves nothing: {control_stdout}")
    });
    assert!(
        detaching.run_dir.join(DETACHED_LOG_NAME).exists(),
        "and the discriminator the negative uses must be present when it DOES detach: \
         {control_stdout}"
    );
    reap_if_alive(child_pid);
}

/// The launcher exits, the child continues, and the owner marker plus the
/// start-time guard identify it.
///
/// ## What this protects
///
/// `review_run_lifetime` keys on the owner *process* being alive, and a live
/// run's owner holds every workspace the run allocated — so `ah review cleanup`
/// and `cleanup-orphans` must refuse to release them. Detaching moves the owner
/// from the process the caller typed into to the child, so the claim is written
/// naming the child, before the launcher prints anything.
///
/// M4 generalized that claim out of `review.rs` so every launching command's
/// detached launch uses one implementation. The half a generalization can
/// quietly lose is the **start time**: pids are reused, and with the pid alone a
/// marker left by a crashed owner starts reading "live" the moment the operating
/// system hands its number to an unrelated process — permanently unreclaimable
/// workspaces, silently, with nothing in any output to suggest it.
///
/// So this drives the real launch and then asks the production reader three
/// questions about its result: is the live child adopted, is the same pid with a
/// different start time refused, and does the adoption end when the child does.
/// The unit cell `test_the_orphan_guard_refuses_a_recycled_pid` covers the
/// reader over hand-written markers; this one covers the marker a real detached
/// launch leaves.
/// @tag ah-cli
/// @tag cli
/// @spec specs/Auto-Daemonization.md
/// @spec specs/Task-Resource-Management.md
#[tokio::test]
async fn test_a_detached_child_survives_its_launcher_and_is_not_orphaned() {
    let root = TempDir::new().expect("tempdir");
    let run_dir = root.path().join("run");
    // Longer than anything asserted below, so "the child continued" is a fact
    // about the launcher and not about how fast the work happened to be.
    let (program, argv) = shell("exec sleep 120");

    let started = Instant::now();
    let outcome = launch_detached_run(DetachedRunRequest {
        program,
        argv,
        run_dir: &run_dir,
        child_env: Vec::new(),
        grace: Duration::from_millis(250),
    })
    .await
    .expect("launch the detached run");
    let elapsed = started.elapsed();
    let launch = match outcome {
        DetachedRunOutcome::Running(launch) => launch,
        DetachedRunOutcome::DiedImmediately { log_tail, .. } => {
            panic!("a child that sleeps for 120s must not read as dead: {log_tail}")
        }
    };

    assert!(
        elapsed < Duration::from_secs(5),
        "the launcher returned rather than waiting for the run: it took {elapsed:?}"
    );
    assert!(
        process_exists(launch.child_pid),
        "and the child it spawned is still running, which is what detaching means"
    );

    // The marker records BOTH halves, and the second is the one at risk.
    let recorded = std::fs::read_to_string(owner_marker_path(&run_dir))
        .expect("the run directory must be claimed");
    let mut fields = recorded.split_whitespace();
    let pid: u32 = fields
        .next()
        .and_then(|field| field.parse().ok())
        .unwrap_or_else(|| panic!("the owner marker must name a pid, got {recorded:?}"));
    assert_eq!(
        pid, launch.child_pid,
        "the marker names the DETACHED CHILD, not the launcher that has already exited"
    );
    let marked_start_time: u64 =
        fields.next().and_then(|field| field.parse().ok()).unwrap_or_else(|| {
            panic!(
                "the marker must record the owner's process start time beside its pid, or a \
                 recycled pid makes this run look live for ever: got {recorded:?}"
            )
        });
    assert_eq!(
        Some(marked_start_time),
        process_start_time(launch.child_pid),
        "and it must be the child's real start time, not a placeholder"
    );

    // The production reader adopts it: an external sweeper asking "may I
    // release this run's workspaces?" is told no.
    assert!(
        owner_marker_names_a_live_process(&run_dir),
        "a detached run whose child is alive is live, so its workspaces are not collectable"
    );

    // The same pid, with a start time that does not match: this is what a
    // recycled pid looks like from the outside, and it must be refused even
    // though the pid is genuinely running.
    write_owner_marker_for(&run_dir, launch.child_pid, Some(marked_start_time + 1))
        .expect("rewrite the marker");
    assert!(
        !owner_marker_names_a_live_process(&run_dir),
        "the start-time half is what tells a live owner from a recycled pid, and dropping it \
         would make a finished run hold its workspaces for ever"
    );

    // And the adoption ends when the child does, which is the other direction:
    // a guard that answered "live" for a dead owner is how a workspace becomes
    // something nothing reclaims.
    write_owner_marker_for(&run_dir, launch.child_pid, Some(marked_start_time))
        .expect("restore the marker");
    kill(launch.child_pid);
    wait_for_exit(launch.child_pid);
    assert!(
        !owner_marker_names_a_live_process(&run_dir),
        "once the child is gone the run is not live, whatever its marker still says"
    );
}

/// A detach handoff that fails settles the children the launcher had already
/// registered.
///
/// ## The residual this closes
///
/// `ah review` registers its reviewers before the execution shape is branched
/// on and before the detach decision, so that no execution path can omit them.
/// That puts the handoff *between* the registration and the settlement, and M3
/// recorded in so many words that it had not closed it: the handoff can itself
/// fail — `current_exe`, the spawn, the early-death check — and on those paths
/// neither this process nor a child settles what this process registered. The
/// parent never goes terminal, so it is not the ordering violation
/// `specs/Task-Resource-Management.md` §6 forbids; it is a run that silently
/// never ends, with rows nothing will ever change again and a caller polling
/// them for ever. For a detached caller that is indistinguishable from a run
/// still working.
///
/// ## How the handoff is made to fail, and why that shape
///
/// The spawn, before any child exists. `spawn_detached_with_output` opens
/// `<run-dir>/detached-run.log` for the child's output, so a **directory** at
/// that path makes the open fail — and it fails before the child is created,
/// which is what makes this case decisive: there is no child that might settle
/// the rows instead, and no process to leak. The other two failure sites
/// (`current_exe`, the liveness check) are not inducible from outside a test
/// process, and all three now take the same path through
/// `hand_off_to_a_detached_child`.
///
/// @tag ah-cli
/// @tag cli
/// @tag fanout
/// @spec specs/Auto-Daemonization.md
/// @spec specs/Task-Resource-Management.md
#[tokio::test]
async fn a_handoff_that_fails_settles_the_children_it_had_already_registered() {
    let fixture = E2eFixture::new();
    // A directory where the child's output file has to go. Nothing else about
    // the run changes.
    std::fs::create_dir_all(fixture.run_dir.join(DETACHED_LOG_NAME))
        .expect("poison the detached log path");

    let output = fixture.review(&["--detach"], true);
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !output.status.success(),
        "a handoff that could not spawn its child is a failed launch, not a started run:\n\
         {combined}"
    );
    assert!(
        !combined.contains("detached: pid "),
        "and no coordinates may be printed for a child that was never created:\n{combined}"
    );

    // Non-vacuity: the run really did register its child before the handoff.
    // Without this, "no child reads running" is a claim about an empty set.
    let children = fixture.child_session_rows().await;
    assert_eq!(
        children.len(),
        1,
        "the run registers its reviewer before it decides to detach, so there has to be a row \
         to settle: {children:?}\n{combined}"
    );

    // The claim.
    let live: Vec<&(String, String)> = children
        .iter()
        .filter(|(_, status)| status == "running" || status == "queued")
        .collect();
    assert!(
        live.is_empty(),
        "the handoff failed AFTER these children were registered, and {live:?} were left \
         non-terminal with nobody to settle them — the residual M3 recorded and M4 \
         closes:\n{combined}"
    );
    let (status, ended_at) = fixture.run_session_row().await;
    assert_eq!(
        status, "failed",
        "and the run itself carries the failure rather than staying `running`:\n{combined}"
    );
    assert!(
        ended_at.is_some(),
        "with an end time, or nothing tells it apart from a run still going:\n{combined}"
    );
}

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

/// A run directory shaped like a live run's, and a recorder to stand in for
/// the releasing `ah` (`WORKSPACE_RELEASER_TEST_ENV`) so a refused or permitted
/// cleanup is observable without a provider. Returns the recorder.
fn write_recorder_run_dir(run_dir: &Path, caller: &Path, workspace: &Path, log: &Path) -> PathBuf {
    std::fs::create_dir_all(run_dir).expect("create the run dir");
    let fake_ah = log.with_file_name("workspace-releaser");
    ah_test_process_tree::write_executable(
        &fake_ah,
        format!("#!/bin/sh\necho \"$@\" >> {}\nexit 0\n", log.display()),
    )
    .expect("write the fake ah");

    let base = git(caller, &["rev-parse", "HEAD"]);
    let manifest = serde_json::json!([{
        "reviewer": "security",
        "workspace": workspace,
        "cleanupToken": "zfs:cow-v2:10:snapshot::clone-security",
        "workingCopy": "cow-overlay",
        "provider": "zfs",
        "taskBranch": "ah-review-security-detached",
        "baseCommit": base,
        "statusFile": run_dir.join("ah-review-security.status"),
    }]);
    std::fs::write(
        run_dir.join("parallel-reviewers.json"),
        serde_json::to_string_pretty(&manifest).expect("encode the manifest"),
    )
    .expect("write the manifest");
    fake_ah
}

/// The pid the launcher printed, out of its own stdout.
fn detached_pid(stdout: &str) -> Option<u32> {
    stdout.lines().find_map(|line| {
        line.strip_prefix("detached: pid ")
            .and_then(|rest| rest.split(',').next())
            .and_then(|pid| pid.trim().parse().ok())
    })
}

fn process_exists(pid: u32) -> bool {
    // SAFETY: signal 0 is an existence probe and changes nothing.
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

/// Stop a detached child and reap it, if it has not gone already.
///
/// This test process is the child's parent — in production the launcher has
/// exited and init is — so without the reap the child lingers as a zombie,
/// which `review_run_owner_is_alive` would still read as a live owner.
fn reap_if_alive(pid: u32) {
    if process_exists(pid) {
        kill(pid);
    }
    let mut status: libc::c_int = 0;
    // SAFETY: waiting on a pid this test process spawned; a child that has
    // already been reaped returns -1, which is fine.
    unsafe {
        libc::waitpid(pid as libc::pid_t, &mut status, 0);
    }
}

fn kill(pid: u32) {
    // SAFETY: a plain TERM to a pid this test spawned.
    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGTERM);
    }
}

/// Wait for a detached child to exit **and reap it**.
///
/// The reap is not hygiene here, it is the assertion's precondition: this test
/// process is the child's parent (in production the launcher has exited and
/// init is), so an unreaped child stays a zombie — and a zombie is still a
/// process as far as `review_run_owner_is_alive` is concerned, which would make
/// the run read as live forever.
///
/// The `DetachedChild` that `launch_detached_run` dropped has handed the child
/// to a reaper thread of this process, which may reap it first: `ECHILD` then
/// means "exited and reaped" as much as reaping it here does. Polling with
/// `WNOHANG` rather than blocking keeps the two waits from depending on which
/// of them the kernel wakes.
fn wait_for_exit(pid: u32) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let mut status: libc::c_int = 0;
        // SAFETY: polling a pid this test process spawned; WNOHANG never blocks.
        let reaped = unsafe { libc::waitpid(pid as libc::pid_t, &mut status, libc::WNOHANG) };
        if reaped == pid as libc::pid_t {
            return;
        }
        if reaped < 0 {
            let error = std::io::Error::last_os_error();
            assert_eq!(
                error.raw_os_error(),
                Some(libc::ECHILD),
                "could not reap {pid}: {error}"
            );
            return;
        }
        assert!(Instant::now() < deadline, "{pid} did not exit within 30s");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// An isolated `AH_HOME` with a daemon of its own, a caller repository, and a
/// review loop that **dies before launching anyone**, so the run fails during
/// setup — after it registered itself. See the module docs for why that is the
/// right forced failure.
struct E2eFixture {
    daemon: PrivateDaemon,
    overlay: PathBuf,
    root: TempDir,
    caller: PathBuf,
    ah_home: PathBuf,
    database: PathBuf,
    config: PathBuf,
    run_dir: PathBuf,
}

impl E2eFixture {
    fn new() -> Self {
        let root = TempDir::new().expect("tempdir");
        let caller = caller_repo(root.path());
        let ah_home = root.path().join("ah-home");
        std::fs::create_dir_all(&ah_home).expect("create AH_HOME");
        let database = ah_home.join("daemon.sqlite");
        let config = root.path().join("config.toml");
        // Empty, so the run cannot inherit the developer's configuration — in
        // particular not an `agents.detach` policy.
        std::fs::write(&config, "").expect("write an empty config");

        let run_dir = caller.join("target").join("ah-review").join("detached-e2e");
        std::fs::create_dir_all(&run_dir).expect("create the run dir");
        // The run's own daemon, fenced, so the run neither adopts nor replaces
        // the suite's.
        let daemon = PrivateDaemon::new(&ah_home);
        // The loop that dies: the setup failure these cells are built on.
        let overlay = root.path().join("overlay");
        std::fs::create_dir_all(overlay.join("loops")).expect("create the loop overlay");
        std::fs::write(
            overlay.join("loops/review-fan-out.mjs"),
            format!("export default function () {{ throw new Error({LOOP_DEATH:?}); }}\n"),
        )
        .expect("write the dying loop");

        Self {
            daemon,
            overlay,
            root,
            caller,
            ah_home,
            database,
            config,
            run_dir,
        }
    }

    /// Put a `git` on this fixture's `PATH` that sleeps before exec'ing the
    /// real one.
    ///
    /// `ah review` resolves `git` through `PATH` (`Command::new("git")`), and
    /// runs it several times — the repository root, the diff, the diffstat, the
    /// changed-file list — before it reaches the step this fixture makes fail.
    /// Slowing it is what makes "the launcher returned while the run was still
    /// going" a deterministic fact rather than a race against an idle machine.
    ///
    /// The delay lasts until [`Self::end_slow_git`]. A cell calls that once it
    /// has asserted what needed the run to still be going, because the run's
    /// settlement runs `git` too: a session's row is made terminal only after
    /// its final Git state is captured (`RunSessions::set_status` →
    /// `session_git::record_end`), dozens of `git` calls for the run and each
    /// reviewer. At 0.6 s each that held a settled run's row at `running` for
    /// about half a minute after its report and its `session.finished`.
    fn install_slow_git_shim(&self) {
        let real_git = which_git();
        let bin = self.root.path().join("slow-bin");
        std::fs::create_dir_all(&bin).expect("create the shim dir");
        let shim = bin.join("git");
        ah_test_process_tree::write_executable(
            &shim,
            format!(
                "#!/bin/sh\n[ -e {} ] || sleep 0.6\nexec {} \"$@\"\n",
                shell_words::quote(&self.fast_git_marker().to_string_lossy()),
                real_git.display()
            ),
        )
        .expect("write the git shim");
    }

    /// The file whose presence makes the slow `git` shim fast.
    fn fast_git_marker(&self) -> PathBuf {
        self.root.path().join("git-is-fast")
    }

    /// End the slow `git` shim's delay ([`Self::install_slow_git_shim`]).
    fn end_slow_git(&self) {
        std::fs::write(self.fast_git_marker(), b"").expect("end the git shim's delay");
    }

    /// The `PATH` an `ah` invocation from this fixture gets: the shim directory
    /// first when one was installed, then the ambient path.
    fn path_env(&self) -> std::ffi::OsString {
        let ambient = std::env::var_os("PATH").unwrap_or_default();
        let bin = self.root.path().join("slow-bin");
        if bin.is_dir() {
            let mut joined = bin.into_os_string();
            joined.push(":");
            joined.push(ambient);
            joined
        } else {
            ambient
        }
    }

    /// The detached child's log, for a failure message: what the run said
    /// about why it settled the way it did.
    fn detached_log(&self) -> String {
        let path = self.run_dir.join(DETACHED_LOG_NAME);
        std::fs::read_to_string(&path)
            .unwrap_or_else(|error| format!("(cannot read {}: {error})", path.display()))
    }

    /// The run id, which is the run directory's name — and, since M8, a session
    /// id.
    fn run_id(&self) -> String {
        self.run_dir
            .file_name()
            .expect("the run dir has a name")
            .to_string_lossy()
            .into_owned()
    }

    fn ah(&self, args: &[&str]) -> std::process::Output {
        let mut command = Command::new(ah_bin());
        command
            .current_dir(&self.caller)
            .env("HOME", self.root.path())
            .env("AH_HOME", &self.ah_home)
            .env("AH_DAEMON_DB_PATH", &self.database)
            .env("AH_TENANT_ID", ORG)
            .env_remove("AH_DETACH_AGENTS")
            .env_remove("IN_AGENT_SHELL")
            .arg("--config")
            .arg(&self.config)
            .args(args);
        self.daemon.configure(&mut command);
        command.reliable_output().expect("run ah")
    }

    /// `ah review changes`, with or without an agent shell around it, launched
    /// inside [`PARENT_SESSION`].
    fn review(&self, extra: &[&str], in_agent_shell: bool) -> std::process::Output {
        self.review_inside(extra, in_agent_shell, Some(PARENT_SESSION))
    }

    /// [`Self::review`] with the enclosing session named by the caller.
    ///
    /// `enclosing` is `None` for the invocation the filed defect was observed
    /// in: a detached run started from a plain shell, with no supervising agent
    /// to have exported `AH_SESSION_ID`. The variable is REMOVED rather than
    /// left to the runner, so whose queue the run publishes to is this cell's
    /// choice and not an artifact of how the suite was invoked.
    fn review_inside(
        &self,
        extra: &[&str],
        in_agent_shell: bool,
        enclosing: Option<&str>,
    ) -> std::process::Output {
        let mut command = Command::new(ah_bin());
        command
            .current_dir(&self.caller)
            .env("HOME", self.root.path())
            .env("AH_HOME", &self.ah_home)
            .env("AH_DAEMON_DB_PATH", &self.database)
            .env("AH_TENANT_ID", ORG)
            .env("PATH", self.path_env())
            .env_remove("AH_DETACH_AGENTS")
            .arg("--config")
            .arg(&self.config)
            .arg("--ah-lib-overlay")
            .arg(&self.overlay)
            .args([
                "review",
                "changes",
                "--reviewers",
                "security",
                "--output-dir",
            ])
            .arg(&self.run_dir)
            .args(extra);
        // The recipient of the run's `session.finished` when there is one. The
        // child inherits it, which is what makes a detached run's event reach
        // the agent that launched it.
        match enclosing {
            Some(session) => command.env("AH_SESSION_ID", session),
            None => command.env_remove("AH_SESSION_ID"),
        };
        if in_agent_shell {
            command.env("IN_AGENT_SHELL", "review");
        } else {
            command.env_remove("IN_AGENT_SHELL");
        }
        self.daemon.configure(&mut command);
        command.reliable_output().expect("run ah review changes")
    }

    /// Wait for the detached run to reach a terminal state, and return its
    /// stored report.
    ///
    /// Read as the stored JSON rather than through `ah session report`'s prose,
    /// because `state` and `outcome` are the two facts under assertion and the
    /// rendering is pinned elsewhere. Polled rather than slept on: the child is
    /// a separate process and the point is that it *does* get there, so a fixed
    /// sleep would be either flaky or slow.
    fn wait_for_finished_report(&self) -> serde_json::Value {
        let path = self.ah_home.join("session-reports").join(format!("{}.json", self.run_id()));
        let deadline = Instant::now() + Duration::from_secs(120);
        let mut last = String::new();
        while Instant::now() < deadline {
            if let Ok(raw) = std::fs::read_to_string(&path) {
                last = raw.clone();
                if let Ok(report) = serde_json::from_str::<serde_json::Value>(&raw) {
                    if report["state"].as_str() == Some("finished") {
                        return report;
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        panic!(
            "the detached run never reached a terminal state; last report:\n{last}\n\
             detached log:\n{}",
            std::fs::read_to_string(self.run_dir.join(DETACHED_LOG_NAME)).unwrap_or_default()
        );
    }

    /// The run's own `sessions` row: its status and end time.
    ///
    /// Read out of the table rather than through `ah session show` because this
    /// cell has no REST server; that command's acceptance of the id is pinned
    /// end to end in `crates/ah-cli/tests/session_report.rs`.
    async fn run_session_row(&self) -> (String, Option<String>) {
        let url = format!("sqlite:{}", self.database.display());
        let db = ah_local_db::Database::open(&url, &Default::default())
            .await
            .expect("open the fixture database");
        sqlx::query_as("SELECT status, ended_at FROM sessions WHERE id = ?")
            .bind(self.run_id())
            .fetch_one(db.pool())
            .await
            .expect("the run registered a session row")
    }

    /// The run's own `sessions` row once it is no longer `running`, waited
    /// for rather than read once.
    ///
    /// A settlement writes the report, then publishes `session.finished`,
    /// then writes the row (`ReviewRun::settle`, children before parents), and
    /// the row only after the session's final Git state has been captured. So
    /// a finished report, or a published event, is not evidence that the row
    /// has been written yet.
    async fn wait_for_settled_run_session_row(&self) -> (String, Option<String>) {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let row = self.run_session_row().await;
            if row.0 != "running" || Instant::now() >= deadline {
                return row;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Every child row this run registered: its id and its status.
    ///
    /// Read out of the table for the same reason `run_session_row` is: this
    /// fixture has no REST server, and `ah session children`'s own acceptance
    /// of the id is pinned in `crates/ah-cli/tests/session_children.rs`.
    async fn child_session_rows(&self) -> Vec<(String, String)> {
        let url = format!("sqlite:{}", self.database.display());
        let db = ah_local_db::Database::open(&url, &Default::default())
            .await
            .expect("open the fixture database");
        sqlx::query_as("SELECT id, status FROM sessions WHERE id LIKE ? ORDER BY id ASC")
            .bind(format!("{}.%", self.run_id()))
            .fetch_all(db.pool())
            .await
            .expect("read the run's child rows")
    }

    /// Every `session.finished` in `session_id`'s queue.
    async fn finished_events_in(&self, session_id: &str) -> Vec<String> {
        let url = format!("sqlite:{}", self.database.display());
        let db = ah_local_db::Database::open(&url, &Default::default())
            .await
            .expect("open the fixture database");
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT kind, summary FROM agent_session_events \
             WHERE org_id = ? AND session_id = ? ORDER BY id ASC",
        )
        .bind(ORG)
        .bind(session_id)
        .fetch_all(db.pool())
        .await
        .expect("read the session's queue");
        rows.into_iter()
            .filter(|(kind, _)| kind == "session.finished")
            .map(|(_, summary)| summary)
            .collect()
    }

    /// `session_id`'s `session.finished` events, waited for rather than read
    /// once.
    ///
    /// The child finishes its stored report BEFORE it publishes
    /// (`ReviewRun::settle_from` writes the report, then attaches), so a
    /// terminal report is not evidence that the event has
    /// landed yet. Polling is what keeps this a claim about the event being
    /// published at all rather than a race against the writer — the same
    /// mistake as the read-before-write one filed against this file's log
    /// assertions.
    async fn wait_for_finished_events_in(&self, session_id: &str) -> Vec<String> {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let events = self.finished_events_in(session_id).await;
            if !events.is_empty() || Instant::now() >= deadline {
                return events;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}
