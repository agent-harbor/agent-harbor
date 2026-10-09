// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah review`'s children and an `ah-lib` workflow's children, in one shape.
//!
//! ## The drift this exists to catch
//!
//! `specs/Auto-Daemonization.md` §"Implementation gap" item 3 asks for "*one*
//! resolution helper plus its flags, *shared by every launching command so
//! their behaviour cannot drift apart*", and then records what happened
//! instead: "`ah review` ... implements (3) and (4) *for itself*". Parentage
//! went the same way. `ah review` recorded it with a bespoke registrar
//! (`crates/ah-cli/src/review_session.rs`, since renamed `run_sessions.rs`), writing
//! `serde_json::json!([run_id]).to_string()` into the column by hand, while the
//! REST server's durable store encoded the same fact its own way for every
//! session an `ah-lib` spawn created.
//!
//! Two implementations do not drift on the commit that adds the second one.
//! They drift on the one after — and the symptom is a `children` query that
//! answers correctly for sessions one path created and wrongly for the other's,
//! which is worse than no query surface because it answers confidently.
//!
//! ## What is real here and what is scripted
//!
//! The run is a REAL `ah review`: the real `claude` binary, the real launcher,
//! the real recorder, the real registrar, writing into the real ledger
//! (`ah_local_db::Database::default_daemon_path` under the run's `AH_HOME`).
//! Only the upstream LLM provider is mocked. The assertion reads the stored
//! column out of that ledger with sqlx — the bytes, not a projection of them.
//!
//! The comparison arm is `ah_local_db::SpawnParentage`, which is **not** a
//! restatement of the expectation: it is the function the REST server's durable
//! session store calls for every `ah-lib` spawn
//! (`crates/ah-rest-server/src/models.rs`). Byte-comparing against it is
//! therefore comparing against what the other path writes. Driving a second
//! real fan-out here to produce those bytes a second time would add minutes and
//! prove the same thing twice;
//! `tests/e2e-tests/loop-modes/tests/fan_out_parentage.rs` is the `ah-lib`
//! arm's own end-to-end case, and it reads its rows out of a daemon rather than
//! out of a helper.

use anyhow::{Context, Result};
use review_harness::review_run::{
    ReviewRunOptions, assert_llm_traffic_was_mocked, log_hint, run_review_command,
};

/// The single reviewer this run fans out to, and therefore the one child whose
/// parentage is under test.
const REVIEWER: &str = "security";

/// The run directory's name, which `ah review` uses as the RUN ID
/// (`crates/ah-cli/src/review/invocation.rs`'s `review_run_id`) and which is therefore the
/// parent session id the child must name.
const RUN_ID: &str = "parentage-shape-run";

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

/// A review run's children and an `ah-lib` workflow's children are
/// indistinguishable in shape from the ledger's point of view.
///
/// @tag fanout
/// @tag e2e
/// @spec specs/Task-Orchestration-SDK.md
#[test]
fn test_review_and_ah_lib_register_through_the_same_path() -> Result<()> {
    require_host!();
    let result = run_review_command(&ReviewRunOptions {
        scenario: "review-recording-cleanup-success.yaml",
        test_name: "review-parentage-shape",
        run_dir_name: RUN_ID,
        reviewers: &[REVIEWER],
        jobs: 1,
        enclosing_session: None,
        working_copy: "worktree",
        project_loop: None,
    })?;
    assert_llm_traffic_was_mocked(&result)?;

    // The run's EXIT STATUS is deliberately not asserted.
    //
    // `ah review` registers the run and its children before the first reviewer
    // is launched — the dispatcher registers them before it hands the run to
    // the loop (`ReviewRun::begin` in `crates/ah-cli/src/review/run.rs`), so a
    // reader that asks the moment the run starts sees the whole fan-out rather
    // than a parent with no children. The rows
    // this case reads therefore exist whatever verdict the reviewers reach, and
    // requiring a pass would make a parentage test fail for a review gate's
    // reasons — which is exactly how a test comes to be read as evidence about
    // something it never looked at.
    //
    // What IS required is that the run reached the registration at all, and
    // that is asserted directly below: a missing row fails, loudly, naming the
    // row.

    let ledger = result.ledger.clone();
    anyhow::ensure!(
        ledger.is_file(),
        "the run registered no ledger at {}; {}",
        ledger.display(),
        log_hint(&result.log)
    );

    let runtime = tokio::runtime::Runtime::new().context("create a runtime to read the ledger")?;
    runtime.block_on(async {
        let database =
            ah_local_db::Database::open_sqlite_path(&ledger, &ah_local_db::PoolConfig::default())
                .await
                .context("open the ledger the review run registered into")?;
        let tenant = ah_local_db::TenantContext::default();
        let sessions = ah_local_db::SessionStore::new(database.pool(), &tenant);

        // The run itself is a session, and the reviewer is its child. Both rows
        // are the premise: without them there is no shape to compare.
        let parent = sessions
            .get(RUN_ID)
            .await
            .context("read the run's own session row")?
            .with_context(|| {
                format!(
                    "the run registered no session for itself; {}",
                    log_hint(&result.log)
                )
            })?;
        let child_id = format!("{RUN_ID}.{REVIEWER}");
        let child = sessions
            .get(&child_id)
            .await
            .context("read the reviewer's child session row")?
            .with_context(|| {
                format!(
                    "the run registered no child session for {REVIEWER}; {}",
                    log_hint(&result.log)
                )
            })?;

        // THE SHAPE. Byte-identical to what the REST durable store writes for
        // an `ah-lib` spawn with the same parentage — because it is the same
        // function. A surviving bespoke registrar fails here the moment the two
        // encodings differ by so much as a space.
        let expected = ah_local_db::SpawnParentage::of_spawner(RUN_ID).encode();
        anyhow::ensure!(
            child.parent_session_ids == expected,
            "the reviewer's parentage column is {actual:?}, and the shared encoding every \
             ah-lib spawn is stored with is {expected:?}. A second parentage implementation \
             survives in `ah review`; {hint}",
            actual = child.parent_session_ids,
            hint = log_hint(&result.log)
        );

        // And ONE decoding rule reads it, which is what "from the ledger's
        // point of view" means: a reader does not have to know which command
        // created a row in order to find its parent.
        let decoded = ah_local_db::SpawnParentage::decode(child.parent_session_ids.as_deref());
        anyhow::ensure!(
            decoded == ah_local_db::SpawnParentage::of_spawner(RUN_ID),
            "one decoding rule must read the reviewer's parentage back as a child of its run, \
             and read {decoded:?}; {}",
            log_hint(&result.log)
        );

        // And the reviewer's agent is a session the DAEMON launched for the
        // loop, through the orchestration SDK, parented under that child row
        // (`launchReviewerSession` in `ah-lib/loops/review-isolation.ts`) — so
        // `ah session children` walks from the run to the reviewer's row to
        // the agent that did the review, and nothing launched it behind the
        // daemon's back.
        let launched: Vec<String> = sessions
            .list()
            .await
            .context("list the ledger's sessions")?
            .into_iter()
            .filter(|session| {
                session.id != child_id
                    && session
                        .parent_session_ids
                        .as_deref()
                        .is_some_and(|parents| parents.contains(&child_id))
            })
            .map(|session| session.id)
            .collect();
        anyhow::ensure!(
            !launched.is_empty(),
            "no session in the ledger is parented under the reviewer's row {child_id}: the \
             reviewer was not launched as a daemon session spawned for it; {}",
            log_hint(&result.log)
        );

        // The run's own row is parentless, and parentless in the SAME way a
        // top-level `ah-lib` workflow's spawns are: `Detached`, not an empty
        // array spelled a second way. Two spellings of "no parent" is the same
        // defect one level up — a reader would have to know both.
        let root = ah_local_db::SpawnParentage::decode(parent.parent_session_ids.as_deref());
        anyhow::ensure!(
            root == ah_local_db::SpawnParentage::Detached,
            "the review run's own row claims a parent ({root:?}); a run started from a \
             developer's shell is parentless by construction; {}",
            log_hint(&result.log)
        );

        Ok::<_, anyhow::Error>(())
    })?;

    Ok(())
}

/// The run directory — and therefore the run id — of the in-place case below.
const IN_PLACE_RUN_ID: &str = "parentage-in-place-run";

/// `ah review` registers its reviewer children on EVERY execution path, not
/// only the prepared-workspaces one.
///
/// ## The gap, measured
///
/// `register_reviewer` had exactly one call site, inside the Rust loop body's
/// prepared-workspaces path, which a run took only when
/// `concurrent_sessions > 1 || working_copy != InPlace`. So this run shape
/// — one reviewer, in the caller's own checkout, which is `ah review`'s
/// DEFAULT (`default_review_execution_runs_in_place_sequentially`) —
/// registered the run's own session and *no children at all*.
///
/// That is not a cosmetic hole. `ah session children` over that state answers
/// "no children" for a run that fanned out to one: confidently, in the
/// agent-facing JSON, for the commonest way the command is invoked. Milestone
/// M2's goal forbids exactly that answer, which is why the milestone grew a
/// deliverable for the registration rather than shipping the query over it.
///
/// ## Why this is an end-to-end case and not a unit test
///
/// The defect was never in a function; every function involved was correct.
/// It was in *which* function the call sat inside — a property of the control
/// flow of a 19,000-line command, reachable only by running it. A unit test of
/// `register_reviewers` would have passed with the defect fully present, and
/// so would a unit test of `uses_prepared_workspaces`. What fails here, and
/// nowhere cheaper, is "drive the default shape and look in the ledger".
///
/// This is the same run as the case above with `working_copy` changed, per
/// `Designing-Automated-Tests.md` §"Test the failure path with the same
/// scaffolding as the success path".
///
/// @tag fanout
/// @tag ah-cli
/// @tag e2e
/// @spec specs/Task-Orchestration-SDK.md
#[test]
fn test_an_in_place_review_registers_its_children_too() -> Result<()> {
    require_host!();
    let result = run_review_command(&ReviewRunOptions {
        scenario: "review-recording-cleanup-success.yaml",
        test_name: "review-parentage-in-place",
        run_dir_name: IN_PLACE_RUN_ID,
        reviewers: &[REVIEWER],
        jobs: 1,
        enclosing_session: None,
        // THE one parameter that differs from the case above, and the one that
        // decided whether any child was registered at all.
        working_copy: "in-place",
        project_loop: None,
    })?;
    assert_llm_traffic_was_mocked(&result)?;

    let ledger = result.ledger.clone();
    anyhow::ensure!(
        ledger.is_file(),
        "the run registered no ledger at {}; {}",
        ledger.display(),
        log_hint(&result.log)
    );

    let runtime = tokio::runtime::Runtime::new().context("create a runtime to read the ledger")?;
    runtime.block_on(async {
        let database =
            ah_local_db::Database::open_sqlite_path(&ledger, &ah_local_db::PoolConfig::default())
                .await
                .context("open the ledger the review run registered into")?;
        let tenant = ah_local_db::TenantContext::default();
        let sessions = ah_local_db::SessionStore::new(database.pool(), &tenant);

        let parent = sessions
            .get(IN_PLACE_RUN_ID)
            .await
            .context("read the run's own session row")?
            .with_context(|| {
                format!(
                    "the run registered no session for itself; {}",
                    log_hint(&result.log)
                )
            })?;

        // THE ASSERTION. Before the fix this row did not exist, because the
        // only `register_reviewer` call site was on a path this run never
        // takes.
        let child_id = format!("{IN_PLACE_RUN_ID}.{REVIEWER}");
        let child = sessions
            .get(&child_id)
            .await
            .context("read the reviewer's child session row")?
            .with_context(|| {
                format!(
                    "an in-place single-reviewer run registered NO child for {REVIEWER}. \
                     `ah session children {IN_PLACE_RUN_ID}` would report no children for a \
                     run that fanned out to one, which is the confident wrong answer M2 \
                     exists to remove; {}",
                    log_hint(&result.log)
                )
            })?;

        // Parented through the shared encoding, so an in-place child and a
        // prepared-workspace child are one shape in the ledger.
        let expected = ah_local_db::SpawnParentage::of_spawner(IN_PLACE_RUN_ID).encode();
        anyhow::ensure!(
            child.parent_session_ids == expected,
            "the in-place reviewer's parentage column is {actual:?} and the shared \
             encoding is {expected:?}; {hint}",
            actual = child.parent_session_ids,
            hint = log_hint(&result.log)
        );

        // And the child is TERMINAL, because the run is over. Registering a
        // child without ever finishing it would trade one defect for another:
        // the parent's row is decided after the reviewer loop returns, and a
        // finished parent over a child still claiming to run is the ordering
        // `specs/Task-Resource-Management.md` §6 forbids — the invariant the
        // fan-out path's `finish_reviewer` batch exists to hold.
        let parent_terminal =
            ah_notification_routing::TerminalOutcome::from_status(&parent.status).is_some();
        let child_terminal =
            ah_notification_routing::TerminalOutcome::from_status(&child.status).is_some();
        anyhow::ensure!(
            child_terminal,
            "the in-place reviewer's child session is still {:?} after the run ended; a \
             child that never reaches a terminal state leaves a finished parent over a \
             live child; {}",
            child.status,
            log_hint(&result.log)
        );
        // And the parent reached a terminal state too, which is what makes the
        // assertion above mean something: "no finished parent over a live
        // child" is satisfied vacuously by a parent that never finished, and a
        // run whose own row stayed `running` would be its own defect. Both
        // ends of the ordering are asserted, so neither can hold by default.
        anyhow::ensure!(
            parent_terminal,
            "the run's own session is still {:?} after the run ended; {}",
            parent.status,
            log_hint(&result.log)
        );

        Ok::<_, anyhow::Error>(())
    })?;

    Ok(())
}
