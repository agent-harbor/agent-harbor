// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The two-state terminal taxonomy, in a real `ah review` run.
//!
//! ## What was wrong without this
//!
//! `issues/2026-09-30-a-session-status-cannot-say-the-work-ended-but-the-resources-live.md`
//! measured it thirty minutes into a live three-reviewer run: the
//! `security-injection` reviewer had written its status file with exit 0 and
//! its agent process was gone, while its session row — and both its siblings'
//! — still read `running`.
//!
//! ```text
//! 88759081-….security-auth|running
//! 88759081-….security-injection|running      # process gone, .status written, exit 0
//! 88759081-….security-secrets|running
//! ```
//!
//! That was deliberate, and the batch that produced it was protecting a real
//! invariant: every child terminal before the parent's single
//! `session.finished`, so a reader following the event into the session graph
//! never finds a finished parent over a child still claiming to run. With one
//! terminal vocabulary there was nothing honest to write at a reviewer's exit
//! — `running` was false about the agent, `completed` false about the clone
//! still on disk — so the batch postponed the write to the one instant when
//! `completed` happened to be true.
//!
//! M3 adds the missing cell (`finished`: the work ended, the resources are
//! still held) and this file is the end-to-end half of it. The two cases are
//! deliberately the two halves that can trade off against each other:
//!
//!   1. the child now says something true *mid-run*, and
//!   2. removing the batch did not cost the invariant the batch held.
//!
//! A fix for either one alone is easy and wrong.
//!
//! ## Why end-to-end, and what is real
//!
//! The lowest-layer tests exist and are not a substitute:
//! `review_session.rs::test_finish_reviewer_transitions_each_child_independently`
//! pins the transitions against a temporary ledger, and
//! `fan_out_parent.rs::test_a_parent_cannot_be_terminal_over_a_live_child`
//! pins the derivation with no database at all. Both would pass with this
//! file's subject fully broken, because what they cannot see is *where in the
//! control flow of a 19,000-line command the transitions are called from*.
//! `ah review` runs its reviewers three different ways and the per-exit
//! transition has to be on the path the run actually takes.
//!
//! The run here is a REAL `ah review`: the real `claude` binary, the real
//! launcher, the real recorder, the real registrar, the real workspace
//! provider, writing into the real ledger. Only the upstream LLM provider is
//! mocked, by `llm-api-proxy test-server` loaded with a scenario from
//! `scenarios/`.
//!
//! ## The window, and why it is not a race
//!
//! Case 1 asserts on a state the run passes *through*, so it has to look while
//! the run is in it. The run is shaped so that the window is wide and
//! deterministic rather than tight: two reviewers with `--jobs 1`, so the
//! first reviewer's `finished` row stands for the whole of the second
//! reviewer's execution — seconds of real agent work against the mock. The
//! sampler polls the ledger every few milliseconds across that window and
//! records every sample, so a miss reports the whole observed sequence rather
//! than "false".

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use review_harness::review_run::{
    ReviewCommandResult, ReviewRunOptions, assert_llm_traffic_was_mocked, log_hint,
    run_review_command, spawn_review_command,
};

/// The reviewers the runs below fan out to.
///
/// Two, because every claim in this file is about one child relative to
/// another: "says so without waiting for its siblings" and "the parent waits
/// for every child" are both vacuous with one reviewer. Two rather than three
/// keeps one real agent run's worth of wall clock out of the suite without
/// weakening either claim — the sibling relation is the same at two.
const REVIEWERS: &[&str] = &["security", "idioms"];

/// How often the ledger is sampled while the run is going.
const POLL: Duration = Duration::from_millis(25);

/// The run id — and run directory name — of the case whose recording daemon
/// refuses to start.
const GUARD_FAILURE_RUN_ID: &str = "review-terminal-taxonomy-guard-failure";

/// Skip — loudly, through `ci-skip-tracker` — when this host cannot run the
/// case, and NEVER substitute a stand-in.
macro_rules! require_host {
    () => {
        if let Some(unavailable) = loop_modes_e2e::unavailable_for(
            review_harness::review_run::AGENT,
            loop_modes_e2e::Seam::SessionEdit,
        ) {
            ci_skip_tracker::record_skipped_test(
                concat!(module_path!(), "::", line!()),
                &unavailable.reason(),
            );
            return Ok(());
        }
    };
}

/// One child row, as the sampler saw it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RowSample {
    status: String,
    /// The workspace the row names, and whether it was still on disk at the
    /// moment the status was read.
    ///
    /// This is what makes "its resources are still held" a measurement rather
    /// than a restatement of the status word: the status is the claim, and the
    /// directory is the fact the claim is about.
    workspace: Option<PathBuf>,
    workspace_exists: bool,
}

/// One sweep of the ledger: every session row this run owns.
#[derive(Debug, Clone)]
struct Sample {
    at: Duration,
    parent: Option<String>,
    children: BTreeMap<String, RowSample>,
}

/// Read every row of this run from the ledger, without disturbing the run.
async fn sample_ledger(
    store: &ah_local_db::SessionStore,
    run_id: &str,
    elapsed: Duration,
) -> Sample {
    let parent = store.get(run_id).await.ok().flatten().map(|record| record.status);
    let mut children = BTreeMap::new();
    for reviewer in REVIEWERS {
        let id = format!("{run_id}.{reviewer}");
        if let Ok(Some(record)) = store.get(&id).await {
            let workspace = record.workspace_path.as_deref().map(PathBuf::from);
            let workspace_exists = workspace.as_deref().is_some_and(Path::exists);
            children.insert(
                (*reviewer).to_string(),
                RowSample {
                    status: record.status,
                    workspace,
                    workspace_exists,
                },
            );
        }
    }
    Sample {
        at: elapsed,
        parent,
        children,
    }
}

/// Start a run and sample its ledger until it exits.
///
/// The sampler opens the ledger once and reuses the connection, because the
/// alternative — a pool per sample, forty times a second — contends with the
/// writer it is watching. It polls from this thread between `try_wait` calls
/// rather than from a second one, so there is no ordering between "the run
/// exited" and "the last sample was taken" to get wrong: the loop always takes
/// one more sample after it observes the exit.
fn watch_run(options: &ReviewRunOptions<'_>) -> Result<(Vec<Sample>, ReviewCommandResult)> {
    let run_id = options.run_dir_name;
    let mut running = spawn_review_command(options)?;
    let ledger = running.ledger().to_path_buf();
    let started = Instant::now();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("build the sampler runtime")?;

    let mut samples = Vec::new();
    // The ledger does not exist until `ah review` opens it, and a run that
    // never opens one is a failure the assertions report rather than something
    // to hang on — so this waits for the FILE, and stops when the run does.
    let mut database: Option<ah_local_db::Database> = None;
    let tenant = ah_local_db::TenantContext::default();
    loop {
        let exited = running.exited()?;
        if database.is_none() && ledger.is_file() {
            database = runtime
                .block_on(ah_local_db::Database::open_sqlite_path(
                    &ledger,
                    &ah_local_db::PoolConfig::default(),
                ))
                .ok();
        }
        if let Some(database) = database.as_ref() {
            let store = ah_local_db::SessionStore::new(database.pool(), &tenant);
            samples.push(runtime.block_on(sample_ledger(&store, run_id, started.elapsed())));
        }
        if exited {
            break;
        }
        std::thread::sleep(POLL);
    }
    let result = running.finish()?;
    Ok((samples, result))
}

/// Render the sampled sequence for a failure message: one line per change.
fn transcript(samples: &[Sample]) -> String {
    let mut lines = Vec::new();
    let mut previous: Option<String> = None;
    for sample in samples {
        let rendered = format!(
            "parent={} {}",
            sample.parent.as_deref().unwrap_or("<absent>"),
            sample
                .children
                .iter()
                .map(|(reviewer, row)| format!(
                    "{reviewer}={} (workspace {})",
                    row.status,
                    if row.workspace_exists {
                        "present"
                    } else {
                        "gone"
                    }
                ))
                .collect::<Vec<_>>()
                .join(" ")
        );
        if previous.as_deref() != Some(rendered.as_str()) {
            lines.push(format!("  +{:>6}ms {rendered}", sample.at.as_millis()));
            previous = Some(rendered);
        }
    }
    format!(
        "observed {} samples, {} distinct states:\n{}",
        samples.len(),
        lines.len(),
        lines.join("\n")
    )
}

/// Statuses that mean the session's work is over, per the one vocabulary
/// `ah agent monitor` exits on.
fn ended(status: &str) -> bool {
    ah_notification_routing::lifecycle_of_status(status)
        == ah_notification_routing::SessionLifecycle::Ended
}

const WORK_ENDED_RUN_ID: &str = "terminal-taxonomy-work-ended-run";

/// A reviewer that has exited says so while its workspace is still on disk,
/// and claims its verdict only once the workspace is gone.
///
/// ## What fails without the fix
///
/// Every sample for the exited reviewer reads `running`, for as long as its
/// sibling keeps going — which is the issue's measurement reproduced: a
/// supervising agent polling the fan-out learns nothing about a reviewer that
/// finished twenty minutes earlier. The first assertion is the one that fails,
/// and it fails with the whole transcript attached.
///
/// ## Why the workspace directory is checked and not just the status word
///
/// "The work ended and its resources are still held" is a claim about two
/// things, and a test that only read the status would be checking that the
/// code writes the string it writes. So each sample also records whether the
/// directory the row NAMES is still on disk, and the assertion is the
/// conjunction: at the moment the row said `finished`, the clone it points at
/// existed. The released half is the same measurement inverted — by the end,
/// the row carries an outcome and the directory is gone.
///
/// @tag session-lifecycle
/// @tag session-supervision
/// @tag fanout
/// @tag e2e
/// @spec specs/Agent-Session-Supervision.md
#[test]
fn test_a_child_reports_work_ended_before_its_resources_are_released() -> Result<()> {
    require_host!();
    let (samples, result) = watch_run(&ReviewRunOptions {
        scenario: "review-recording-cleanup-success.yaml",
        test_name: "review-terminal-taxonomy-work-ended",
        run_dir_name: WORK_ENDED_RUN_ID,
        reviewers: REVIEWERS,
        // Sequential, so the first reviewer's post-exit state lasts for the
        // whole of the second reviewer's run.
        jobs: 1,
        // Not `in-place`: `uses_prepared_workspaces` has to be true for the
        // reviewers to get workspaces of their own, and a workspace of their
        // own is the resource the new state exists to be honest about.
        working_copy: "worktree",
        enclosing_session: None,
        run_dir: None,
    })?;
    assert_llm_traffic_was_mocked(&result)?;
    let hint = log_hint(&result.log);
    let transcript = transcript(&samples);

    anyhow::ensure!(
        !samples.is_empty(),
        "the run registered nothing in {}; {hint}",
        result.ledger.display()
    );

    // THE ASSERTION. One reviewer's row says its work ended while the other's
    // still says `running`, and the first one's workspace is still on disk.
    let work_ended = samples.iter().find_map(|sample| {
        let finished: Vec<&String> = sample
            .children
            .iter()
            .filter(|(_, row)| row.status == "finished" && row.workspace_exists)
            .map(|(reviewer, _)| reviewer)
            .collect();
        let running: Vec<&String> = sample
            .children
            .iter()
            .filter(|(_, row)| row.status == "running")
            .map(|(reviewer, _)| reviewer)
            .collect();
        (!finished.is_empty() && !running.is_empty()).then(|| {
            (
                sample.at,
                finished[0].clone(),
                running[0].clone(),
                sample.parent.clone(),
            )
        })
    });
    let (at, exited_reviewer, live_sibling, parent_then) = work_ended.with_context(|| {
        format!(
            "no sample showed one reviewer's row reading `finished` with its workspace still \
             on disk while a sibling read `running`. That is the state the taxonomy was \
             missing: a reviewer whose agent has exited and whose clone is still held had to \
             claim `running`, so a supervising agent polling the fan-out mid-run saw no \
             progress at all until the whole run ended.\n{transcript}\n{hint}"
        )
    })?;

    // And the parent was NOT terminal at that moment, which is the other half
    // of the same fact: the run is still going, and the child is ahead of it.
    anyhow::ensure!(
        parent_then.as_deref().is_some_and(|status| !ended(status)),
        "at +{}ms {exited_reviewer} read `finished` while {live_sibling} was still running \
         and the run itself read {:?}. A terminal parent over a live child is the ordering \
         `specs/Task-Resource-Management.md` §6 forbids.\n{transcript}\n{hint}",
        at.as_millis(),
        parent_then
    );
    // The released half, from the final state: every child's row carries a
    // verdict rather than `finished`, and the clone it named is gone.
    //
    // The row count is checked first, because the loop below is satisfied by an
    // empty map — a run that registered no children at all would otherwise walk
    // past every assertion in it.
    let last = samples.last().expect("non-empty, checked above");
    anyhow::ensure!(
        last.children.len() == REVIEWERS.len(),
        "the run's last sample holds {} of {} children, so the per-child \
         assertions below would have run against fewer rows than the run fanned \
         out to; {hint}",
        last.children.len(),
        REVIEWERS.len()
    );
    for (reviewer, row) in &last.children {
        // Two checks rather than one, and the second is strictly the stronger:
        // `ended` also admits `finished` and `reclaimed`, which carry no
        // verdict. Both are here for the failure MESSAGE — a row still reading
        // `running` and a row stuck at `finished` are different defects, and a
        // single assertion would report the second's message for the first.
        anyhow::ensure!(
            ended(&row.status),
            "{reviewer} is still {:?} after the run ended; {hint}",
            row.status
        );
        anyhow::ensure!(
            ah_notification_routing::TerminalOutcome::from_status(&row.status).is_some(),
            "{reviewer}'s final row is {:?}, which carries no verdict. Once a reviewer's \
             workspace has been released its row must say how its work ended, or the \
             fan-out's roll-up and the run's report disagree about every child.\n\
             {transcript}\n{hint}",
            row.status
        );
        anyhow::ensure!(
            !row.workspace_exists,
            "{reviewer}'s row claims the released state {:?} while the workspace it names \
             ({}) is still on disk. That is the OTHER lie the batch avoided telling, and it \
             orphans the clone: the row is no longer anything that names it as live.\n{hint}",
            row.status,
            row.workspace.as_deref().unwrap_or(Path::new("<none>")).display()
        );
    }

    // Ordering, from the sequence rather than from two end states: for the
    // reviewer observed above, `finished` was seen strictly before any sample
    // in which that reviewer carried a verdict.
    let first_finished = samples
        .iter()
        .position(|sample| {
            sample
                .children
                .get(&exited_reviewer)
                .is_some_and(|row| row.status == "finished")
        })
        .expect("the sample that matched above is in the sequence");
    let first_verdict = samples.iter().position(|sample| {
        sample.children.get(&exited_reviewer).is_some_and(|row| {
            ah_notification_routing::TerminalOutcome::from_status(&row.status).is_some()
        })
    });
    anyhow::ensure!(
        first_verdict.is_some_and(|verdict| verdict > first_finished),
        "{exited_reviewer} must reach `finished` BEFORE it reaches a verdict; the work-ended \
         sample is #{first_finished} and the first verdict sample is {first_verdict:?}.\n\
         {transcript}\n{hint}"
    );

    Ok(())
}

const ORDERING_RUN_ID: &str = "terminal-taxonomy-ordering-run";

/// With per-child transitions in place, the run still publishes exactly one
/// `session.finished`, and the parent never reaches a terminal status over a
/// child that has not.
///
/// ## The regression this exists to catch
///
/// The batch in `ReviewRunSessions::finish_reviewer` was a workaround for a
/// missing status, and M3 removes it. It was also, by accident, what made the
/// ordering hold: the children went terminal in the statement before the
/// parent did, so there was no window. Replacing it with per-child transitions
/// reopens that window, and nothing about the new states closes it on its own.
///
/// What closes it is two things, and this case is where both are exercised at
/// once in the shape that motivated them: `FanOutParent::finished_run` returns
/// `None` while any child is still going, so the value the publisher needs
/// does not exist before the ordering is satisfied; and
/// `ReviewRunSessions::finish_run` sweeps any child the run never settled
/// before it writes the parent's status.
///
/// ## What is measured, and what is not
///
/// The event is real here, not inferred: the run is given an enclosing session
/// (`AH_SESSION_ID`), so `ProgressChannel::attach` resolves that session as the
/// recipient and the one `session.finished` lands in the ledger's
/// `agent_session_events` table, where this counts the rows for this run's
/// subject. The option is set rather than left to whatever the test runner
/// exported so that the recipient is a session this case named — M5 made the
/// run's own registration the fallback recipient, so an unset `AH_SESSION_ID`
/// would still publish, just addressed to the run itself.
///
/// The ordering itself is read off the sampled sequence rather than off the
/// end state, because the end state is identical whether the ordering held or
/// not — in both cases everything is terminal.
///
/// @tag session-lifecycle
/// @tag session-supervision
/// @tag fanout
/// @tag e2e
/// @spec specs/Agent-Session-Supervision.md
/// @spec specs/Task-Resource-Management.md
#[test]
fn test_a_run_publishes_session_finished_only_after_every_child_is_terminal() -> Result<()> {
    require_host!();
    let (samples, result) = watch_run(&ReviewRunOptions {
        scenario: "review-recording-cleanup-success.yaml",
        test_name: "review-terminal-taxonomy-ordering",
        run_dir_name: ORDERING_RUN_ID,
        reviewers: REVIEWERS,
        jobs: 1,
        working_copy: "worktree",
        // So the run has somewhere to publish its one event.
        enclosing_session: Some("ses_terminal_taxonomy_supervisor"),
        run_dir: None,
    })?;
    assert_llm_traffic_was_mocked(&result)?;
    let hint = log_hint(&result.log);
    let transcript = transcript(&samples);

    anyhow::ensure!(
        !samples.is_empty(),
        "the run registered nothing in {}; {hint}",
        result.ledger.display()
    );

    // THE ORDERING. Not one sample may show the parent terminal while a child
    // of its own is not.
    for sample in &samples {
        let Some(parent) = sample.parent.as_deref() else {
            continue;
        };
        if !ended(parent) {
            continue;
        }
        let live: Vec<String> = sample
            .children
            .iter()
            .filter(|(_, row)| !ended(&row.status))
            .map(|(reviewer, row)| format!("{reviewer}={}", row.status))
            .collect();
        anyhow::ensure!(
            live.is_empty(),
            "at +{}ms the run read {parent:?} while {} of its children were not terminal \
             ({}). A reader that follows `session.finished` into the session graph must \
             never find a finished parent over a child still claiming to run \
             (`specs/Task-Resource-Management.md` §6).\n{transcript}\n{hint}",
            sample.at.as_millis(),
            live.len(),
            live.join(", ")
        );
    }

    // The parent did reach a terminal status, which is what stops the loop
    // above from holding vacuously: "no terminal parent over a live child" is
    // satisfied by a parent that never finished.
    let last = samples.last().expect("non-empty, checked above");
    anyhow::ensure!(
        last.parent.as_deref().is_some_and(ended),
        "the run's own row is {:?} after it exited, so the ordering above held for the \
         wrong reason; {hint}",
        last.parent
    );
    anyhow::ensure!(
        last.children.len() == REVIEWERS.len(),
        "the run registered {} of {} children, so the ordering above was checked against \
         fewer rows than the run fanned out to; {hint}",
        last.children.len(),
        REVIEWERS.len()
    );

    // EXACTLY ONE event, for the whole fan-out. "One notification per unit of
    // work the caller asked for" — two reviewers are one review.
    let runtime = tokio::runtime::Runtime::new().context("a runtime to read the event queue")?;
    let finished_events = runtime.block_on(async {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect(&format!("sqlite:{}", result.ledger.display()))
            .await
            .context("open the ledger's event queue")?;
        // `correlation_id` IS the subject id for both `session.finished` and
        // `session.slow` (`AgentSessionProducers::publish_finished` sets
        // `.with_correlation_id(&run.subject_id)`), and it is what the
        // coalescing contract is keyed on. `retracted` is read too, because a
        // retraction is appended as a row rather than recorded as a deletion:
        // counting rows without it would count a withdrawn `session.slow`.
        let rows: Vec<(String, String, i64)> = sqlx::query_as(
            "SELECT kind, source, retracted FROM agent_session_events \
             WHERE correlation_id = ? ORDER BY id",
        )
        .bind(ORDERING_RUN_ID)
        .fetch_all(&pool)
        .await
        .context("read agent_session_events")?;
        Ok::<_, anyhow::Error>(rows)
    })?;
    let finished: Vec<&(String, String, i64)> = finished_events
        .iter()
        .filter(|(kind, source, retracted)| {
            kind == "session.finished"
                && *retracted == 0
                // A retraction row carries the superseded event's KIND, so
                // filtering on the kind alone would count the withdrawal of a
                // `session.slow` as a second `session.finished`.
                && source != ah_notification_routing::RETRACTION_SOURCE
        })
        .collect();
    anyhow::ensure!(
        finished.len() == 1,
        "the run published {} `session.finished` events for subject {ORDERING_RUN_ID} and must \
         publish exactly one; every event seen for it was {finished_events:?}. Zero means the \
         parent never reached a terminal state — which is what happens when a child is left \
         non-terminal, because `FanOutParent::finished_run` answers `None` until every child \
         has a verdict. More than one means the fan-out published per reviewer.\n{hint}",
        finished.len()
    );

    Ok(())
}

/// Make `link` a link to the directory `target`, of the kind the run-directory
/// guard refuses on this host.
///
/// A symlink on Unix. A directory junction (`mklink /J`) on Windows: a
/// name-surrogate reparse point, which `symlink_metadata` reports as a symlink,
/// and which — unlike `std::os::windows::fs::symlink_dir` — needs neither
/// Developer Mode nor elevation, so the case does not depend on how the host
/// was set up.
fn link_directory(target: &Path, link: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
            .with_context(|| format!("symlink {} to {}", link.display(), target.display()))
    }
    #[cfg(windows)]
    {
        let output = std::process::Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(link)
            .arg(target)
            .output()
            .context("run `mklink /J`")?;
        anyhow::ensure!(
            output.status.success(),
            "`mklink /J {} {}` failed: {}{}",
            link.display(),
            target.display(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    }
}

/// A run whose recording daemon refuses to start still settles the children it
/// had already registered.
///
/// ## The gap this closes, and why it needed a seam
///
/// M3 moved `ReviewRecordingDaemonGuard::new(..)?` inside the review's `async`
/// block so that a recording daemon which will not start takes the same tail as
/// every other setup failure — `finish_unreported_run`, then `finish_run`,
/// which settles every live child before it writes the parent's terminal
/// status. It ticked the code change and explicitly did **not** claim coverage,
/// for a stated reason: proving the settlement needs a run whose recording
/// daemon refuses to start, and the harness had no way to produce one. A unit
/// test of `new()` returning `Err` would have pinned the premise and not the
/// thing that matters.
///
/// The failure is reachable rather than theoretical, and it is a property of
/// the **run directory**: `ReviewCleanupRoot::open` opens it with
/// `O_RDONLY|O_DIRECTORY|O_NOFOLLOW`, so a directory that `create_dir_all`
/// accepts and that open refuses is a symlink to a directory. In
/// production that directory is nameable through `AH_REVIEW_DETACHED_RUN_DIR`,
/// which a detached child is pinned to. `ReviewRunOptions::run_dir` is the
/// seam that lets a case name one here (M4).
///
/// M3 predicted `ELOOP` for that open and the measured errno is `ENOTDIR`:
/// with `O_DIRECTORY` also set, Linux rejects a symlink for not being a
/// directory before it reaches the `O_NOFOLLOW` check. Nothing below asserts on
/// an errno, deliberately — the premise is asserted as "the run failed, and the
/// message names the run directory it could not open" — so a kernel that
/// answered the other way would not turn this case green over an unsettled
/// child.
///
/// ## What is asserted, and what would make it vacuous
///
/// The point is not that the run fails — it is that the children registered
/// *before* the guard was constructed do not survive as `running` with nobody
/// to settle them. `ah review` registers its reviewers before the execution
/// shape is branched on, which is the right place and which puts the guard's
/// construction after them. So two things have to hold together: the run must
/// have registered its children (otherwise "no child is non-terminal" is true
/// of an empty set), and every registered child must be terminal.
///
/// Both are asserted, and the child count is compared against the fan-out the
/// run was asked for rather than against whatever happened to be in the ledger.
///
/// On Windows `ReviewCleanupRoot::open` has no `O_NOFOLLOW` open and refuses
/// the same directory through `symlink_metadata` instead: a run directory that
/// is a symlink or a junction is "not a non-symlink directory". The case runs
/// there with a junction (see [`link_directory`]), so the premise is the same
/// property of the run directory reached through the other platform branch.
///
/// @tag fanout
/// @tag e2e
/// @tag session-lifecycle
/// @tag session-supervision
/// @spec specs/Auto-Daemonization.md
/// @spec specs/Task-Resource-Management.md
#[test]
fn a_recording_daemon_that_will_not_start_still_settles_the_registered_children() -> Result<()> {
    require_host!();

    // A real directory, and a symlink to it. `--output-dir` names the symlink:
    // `create_dir_all` is happy (the target exists), and
    // `ReviewCleanupRoot::open` refuses it (measured: `ENOTDIR`, not the
    // `ELOOP` M3 predicted — see the doc comment).
    let anchor = tempfile::TempDir::new().context("create the run-directory anchor")?;
    let real = anchor.path().join("real-run-directory");
    std::fs::create_dir_all(&real).context("create the real run directory")?;
    let linked = anchor.path().join(GUARD_FAILURE_RUN_ID);
    link_directory(&real, &linked).context("link the run directory")?;

    let result = run_review_command(&ReviewRunOptions {
        scenario: "review-recording-cleanup-success.yaml",
        test_name: "review-terminal-taxonomy-guard-failure",
        run_dir_name: GUARD_FAILURE_RUN_ID,
        reviewers: REVIEWERS,
        jobs: 1,
        working_copy: "worktree",
        enclosing_session: None,
        run_dir: Some(&linked),
    })?;
    let hint = log_hint(&result.log);
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&result.output.stdout),
        String::from_utf8_lossy(&result.output.stderr)
    );

    // The premise: the guard really did refuse. Asserted so that a future
    // change which makes the symlink acceptable turns this case into a visible
    // failure instead of a silent pass over a run that succeeded.
    anyhow::ensure!(
        !result.output.status.success(),
        "the run was supposed to fail when its recording daemon's cleanup anchor \
         refused the symlinked run directory, and it succeeded;\n{combined}\n{hint}"
    );
    // And it failed for THIS reason. Without this the case would be satisfied by
    // any failure that happened to leave the children terminal — a refused
    // reviewer, a missing scenario, a bad flag — and would stop being about the
    // recording daemon's cleanup anchor the moment something earlier broke.
    anyhow::ensure!(
        combined.contains("opening review run directory"),
        "the failure has to be the cleanup anchor refusing the run directory, not something \
         that happened to fail earlier;\n{combined}\n{hint}"
    );

    let runtime = tokio::runtime::Runtime::new().context("a runtime to read the ledger")?;
    let (parent, children) = runtime.block_on(async {
        let database = ah_local_db::Database::open_sqlite_path(
            &result.ledger,
            &ah_local_db::PoolConfig::default(),
        )
        .await
        .context("open the run's ledger")?;
        let tenant = ah_local_db::TenantContext::default();
        let store = ah_local_db::SessionStore::new(database.pool(), &tenant);
        let parent = store
            .get(GUARD_FAILURE_RUN_ID)
            .await
            .context("read the run's own row")?
            .map(|record| record.status);
        let mut children = BTreeMap::new();
        for reviewer in REVIEWERS {
            let id = format!("{GUARD_FAILURE_RUN_ID}.{reviewer}");
            if let Some(record) = store.get(&id).await.context("read a child row")? {
                children.insert((*reviewer).to_string(), record.status);
            }
        }
        Ok::<_, anyhow::Error>((parent, children))
    })?;

    // Non-vacuity, first: the run got far enough to register its children.
    // Without this, "no child reads running" is a claim about an empty set.
    anyhow::ensure!(
        children.len() == REVIEWERS.len(),
        "the run registered {} of {} children, so the assertion below would be about fewer \
         rows than the run fanned out to; rows were {children:?}\n{hint}",
        children.len(),
        REVIEWERS.len()
    );

    // The claim. A child left `running` here is a row nothing will ever
    // change again, and a caller polling it waits for ever.
    // `lifecycle_of_status` rather than `TerminalOutcome::from_status`: the
    // latter answers `None` for both of M3's new states, so it would class a
    // legitimately `finished` child as live. This is the same vocabulary
    // `ah agent monitor` exits on.
    let live: Vec<(&String, &String)> = children
        .iter()
        .filter(|(_, status)| !ah_notification_routing::lifecycle_of_status(status).has_ended())
        .collect();
    anyhow::ensure!(
        live.is_empty(),
        "the recording daemon refused to start AFTER these children were registered, and \
         {live:?} were left non-terminal with nobody to settle them — the residual M3 recorded \
         and M4 owns. Every row was {children:?}, the parent read {parent:?}\n{hint}"
    );
    anyhow::ensure!(
        parent.as_deref() == Some("failed"),
        "and the run itself has to carry the failure rather than stay `running`: {parent:?}\
         \n{hint}"
    );

    Ok(())
}
