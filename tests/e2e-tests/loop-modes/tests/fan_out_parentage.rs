// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A real fan-out's parentage, read out of the daemon's own ledger.
//!
//! ## Why this suite and not only the unit tests
//!
//! `ah-lib/tests/fan-out-parentage.test.ts` pins the spawn helper's decision at
//! the SDK seam: it proves the request body carries the right parent. That is
//! the lowest meaningful layer and it is not coverage for "a fan-out is
//! parented", because three things sit between that request and a supervising
//! agent's answer — the REST handler that stores the column, the durable store
//! that encodes it, and the DAG route that serves it back. Each has its own
//! chance to flatten, drop or re-derive the chain, and a change to any of them
//! leaves the unit tests green.
//!
//! So this case drives the REAL `ah` binary, the real private daemon and the
//! real `ah-lib` design loop, and then asks the daemon — over
//! `GET /api/v1/tasks/{id}/sessions`, the route a supervising agent reads —
//! what the run left behind. Only the LLM provider is mocked, by
//! `llm-api-proxy test-server` loaded with this crate's `design-fanout.yaml`.
//!
//! ## Why the run needs an enclosing session
//!
//! `ah exec` opens a task and deliberately launches no session of its own
//! (`crates/ah-cli/src/exec_cmd.rs`: "a workflow run must not launch an agent
//! session"), so a fan-out started from a developer's shell is *correctly*
//! parentless — that is the "parentless by construction" half of M1, and
//! `test_a_spawn_outside_any_session_is_parentless_not_misparented` is where it
//! is asserted. The case that needs an end-to-end proof is the other half: a
//! loop running INSIDE a session, which is how `ah design` is reached from an
//! agent's own shell and how the refinement campaign's supervising agent drives
//! its rounds. So the test creates a real session in the private daemon and runs
//! the command as that session, which is what the recorder does in production
//! (`crates/ah-tui/src/record.rs` injects `AH_SESSION_ID`).

use loop_modes_e2e::{LoopModeTest, Seam};

/// Skip — loudly — when `ah`, the agent CLI or the mock provider is absent.
///
/// A skip is RECORDED rather than printed, for the reason `loop_modes.rs` gives:
/// a skip that only reaches stderr is invisible to `just test-results`, so a
/// suite that quietly skipped everything would look like a passing run.
macro_rules! require_agent {
    ($agent:expr, $seam:expr) => {
        if let Some(unavailable) = loop_modes_e2e::unavailable_for($agent, $seam) {
            ci_skip_tracker::record_skipped_test(
                concat!(module_path!(), "::", line!()),
                &unavailable.reason(),
            );
            return Default::default();
        }
    };
}

/// The style directions this case explores. Two, because the claim is about one
/// parented row PER exploring session and two is the smallest number that can
/// distinguish "each child names the spawner" from "one child does".
const STYLES: [&str; 2] = ["Minimalist", "Brutalist"];

/// Whether a session row from the DAG route is one of the fan-out's
/// explorations.
///
/// Read off the metadata the loop attaches to the spawn
/// (`ah-lib/loops/rigid/design.ts` sends `{ phase: 'explore', … }`, which the
/// handler stores as the `sdk.metadata` label) rather than off the prompt text,
/// so a reworded prompt template does not silently empty this set.
fn is_exploration(session: &serde_json::Value) -> bool {
    session["labels"]["sdk.metadata"]
        .as_str()
        .is_some_and(|metadata| metadata.contains("\"phase\":\"explore\""))
}

/// A real fan-out driven through the loop-modes harness leaves one parented row
/// per exploring session in the daemon's own ledger.
///
/// @tag fanout
/// @tag e2e
/// @spec specs/Task-Orchestration-SDK.md
#[test]
fn test_a_real_fan_out_is_parented_in_the_ledger_the_daemon_serves() {
    require_agent!("claude", Seam::SessionEdit);
    let t = LoopModeTest::new("claude", "design-fanout.yaml").expect("prepare loop-mode test");

    // The session the command runs inside. A real row in the private daemon:
    // the spawn path refuses a parent that is not a session, so an invented id
    // would turn every spawn into a 404 instead of a parented row.
    let enclosing = t.create_enclosing_session("the campaign a design fan-out runs inside");

    let mut args: Vec<String> = vec![
        "design".into(),
        "--loop".into(),
        "rigid".into(),
        "--agent".into(),
        "claude".into(),
    ];
    for style in STYLES {
        args.push("--styles".into());
        args.push(style.into());
    }
    args.extend(
        [
            "--max-rounds",
            "3",
            "--score-threshold",
            "8",
            "--content-dir",
            "previews",
            "logo",
            "A mark for a task manager",
        ]
        .iter()
        .map(|arg| (*arg).to_string()),
    );
    let borrowed: Vec<&str> = args.iter().map(String::as_str).collect();

    let (stdout, stderr, ok) =
        t.run_ah_with_env(&borrowed, &[("AH_SESSION_ID", enclosing.as_str())]);
    let trace = t.prompt_trace();
    assert!(ok, "{stdout}\n{stderr}\n--- prompts seen ---\n{trace}");

    let tasks = t.workflow_tasks();
    assert_eq!(
        tasks.len(),
        1,
        "the run should have opened exactly one workflow task: {tasks:#?}"
    );
    let sessions = t.task_sessions(&tasks[0].id);
    assert!(
        !sessions.is_empty(),
        "the daemon's ledger holds no session for the run's task"
    );

    // The fan-out really happened — otherwise "every child is parented" would be
    // vacuously true of no children at all, which is the shape of pass this
    // whole campaign exists to stop producing.
    //
    // Counted in the LEDGER rather than off the concept directories the agents
    // write. What this case is about is the row, and the artifacts are a
    // different claim with a different owner: `loop_modes.rs`'s
    // `drive_design_fanout` asserts them, so a scenario whose explorer skips a
    // write fails there — loudly, and about the right thing — rather than
    // failing here about parentage.
    let explorations: Vec<&serde_json::Value> =
        sessions.iter().filter(|session| is_exploration(session)).collect();
    assert_eq!(
        explorations.len(),
        STYLES.len(),
        "the ledger should hold one exploring session per direction, and holds {}\n--- stdout \
         ---\n{stdout}\n--- stderr ---\n{stderr}\n--- sessions ---\n{sessions:#?}\n--- prompts \
         seen ---\n{trace}",
        explorations.len()
    );

    // ONE PARENTED ROW PER EXPLORING SESSION, and the parent is the session the
    // command ran inside — not the task, not the first child, not nothing.
    for exploration in &explorations {
        let parents: Vec<&str> = exploration["parentSessionIds"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|id| id.as_str())
            .collect();
        assert_eq!(
            parents,
            vec![enclosing.as_str()],
            "an exploring session must name the enclosing session as its parent, and names \
             {parents:?}: {exploration:#?}"
        );
    }

    // And no OTHER phase of the same run slipped past the spawn helper. Stated
    // over every session the run created rather than over the explorations
    // alone, because the defect M1 closes was never specific to one phase: the
    // helper either records parentage for everything that goes through it or the
    // query surface answers confidently and wrongly for whatever it missed.
    let orphans: Vec<&serde_json::Value> = sessions
        .iter()
        .filter(|session| {
            session["parentSessionIds"].as_array().is_none_or(|parents| parents.is_empty())
        })
        .collect();
    assert!(
        orphans.is_empty(),
        "the run left {} session(s) with no recorded parent, so a supervising agent asking what \
         this run fanned out into is told less than the truth: {orphans:#?}",
        orphans.len()
    );

    t.assert_only_the_named_agent_spoke();
}
