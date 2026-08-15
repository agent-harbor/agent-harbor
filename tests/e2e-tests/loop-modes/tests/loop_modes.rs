// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Every loop mode, driven through the real `ah` binary, once per supported
//! agent CLI.
//!
//! Only the agent is scripted (see `src/bin/scripted_agent.rs`). Provider
//! discovery, the ah-lib loop body, prompt rendering from ah-lib templates,
//! file writes and the phase gates all run unmodified in a child process.
//!
//! The per-agent expansion is not ceremony: the five supported agents have
//! five different argv contracts, and a loop that had become claude-shaped
//! would pass a claude-only suite.

use loop_modes_e2e::{LoopModeTest, ah_binary};

/// Skip cleanly when `ah` has not been built, rather than failing a developer
/// who ran this crate's tests directly.
macro_rules! require_ah {
    () => {
        if ah_binary().is_none() {
            // Recorded, not printed: `eprintln!` is disallowed here (see
            // specs/Public/Logging-Guidelines.md) precisely because a skip that
            // only reaches stderr is invisible to `just test-results`.
            ci_skip_tracker::record_skipped_test(
                concat!(module_path!(), "::", line!()),
                "the `ah` binary has not been built",
            );
            return;
        }
    };
}

fn setup(agent: &str, scenario: &str) -> LoopModeTest {
    LoopModeTest::new(agent, scenario).expect("prepare loop-mode test")
}

/// The line `ah spec new --deep` prints when generation ends and the refinement
/// campaign begins. Both the assertion and the stop condition read it, so the
/// two can never drift apart.
const HANDOFF_TO_REFINEMENT: &str = "handing off to the refinement campaign";

// ---------------------------------------------------------------------------
// ah spec new
// ---------------------------------------------------------------------------

fn drive_spec_new_quick(agent: &str) {
    require_ah!();
    let t = setup(agent, "spec-new-quick.yaml");

    t.run_ah_ok(&[
        "spec",
        "new",
        "--quick",
        "--only-agents",
        "--include",
        agent,
        "--project-name",
        "demo",
        "Build a task manager with offline-first sync",
    ]);

    assert!(
        t.exists("specs/demo/Spec.md"),
        "quick mode must write Spec.md"
    );
    assert!(
        t.read("specs/demo/Spec.md").contains("Task Manager Specification"),
        "the document must be what the agent returned"
    );

    // The Tier-1 document is part of every mode's core suite.
    let ar = t.read("specs/demo/Authoritative-Requirements.md");
    assert!(ar.contains("# Authoritative Requirements"));
    assert!(
        ar.contains("> Build a task manager with offline-first sync"),
        "the developer's own words must be quoted verbatim"
    );

    // Quick "skips refinement entirely" — no index, no deep documents.
    assert!(!t.exists("specs/demo/Spec-Index.md"));
    assert!(!t.exists("specs/demo/PRD.md"));

    // The run must not outlive itself.
    //
    // `ah exec` opens a task per workflow run and mints a manager-scoped SDK
    // token for it. That token's own JWT expiry is THIRTY DAYS out, and the
    // daemon's only early revocation is `ensure_task_not_terminal` — the task
    // reaching a terminal status. So a run that ends without closing its task
    // leaves a live credential behind for a month, and every `ah spec new` /
    // `ah plan new` / `ah research` mints another;
    // `specs/Public/Task-Orchestration-SDK.md` promises the opposite. The task
    // row also keeps listing as live work in the dashboard.
    //
    // This is asserted here, on a real end-to-end run, because the property is
    // about the CLI actually making the call — a server-side test of the close
    // route would pass just as happily with nothing calling it.
    let tasks = t.workflow_tasks();
    assert_eq!(
        tasks.len(),
        1,
        "the run should have opened exactly one workflow task: {tasks:#?}"
    );
    let task = &tasks[0];
    assert!(
        task.prompt.starts_with("ah exec spec new"),
        "unexpected workflow task: {task:#?}"
    );
    assert_eq!(
        task.status, "completed",
        "a workflow run that succeeded must leave its task terminal, not {}",
        task.status
    );
    assert!(
        !t.sdk_token_is_honoured(&task.id),
        "the finished run's task still honours SDK tokens; its credential outlives it"
    );
}

fn drive_spec_new_deep(agent: &str) {
    require_ah!();
    let t = setup(agent, "spec-new-deep.yaml");

    // Deep is "generate THEN refine to the convergence gate". Only the first
    // half runs on the seam this harness scripts — the campaign it hands off to
    // launches a supervising agent, and is covered by the `spec_refine_*`
    // modes. So the run is stopped at the hand-off line and generation is
    // asserted; the deadline is the backstop for a run that never gets there.
    let stdout = t.run_ah_bounded(
        &[
            "spec",
            "new",
            "--deep",
            "--only-agents",
            "--include",
            agent,
            "--project-name",
            "demo",
            "Build a task manager with offline-first sync",
        ],
        25,
        Some(HANDOFF_TO_REFINEMENT),
    );

    for file in ["PRD.md", "Architecture.md", "API.md", "Spec-Index.md"] {
        assert!(
            t.exists(&format!("specs/demo/{file}")),
            "deep mode must write {file}; prompts seen:
{}",
            t.prompt_trace()
        );
    }
    // Each document must come from ITS OWN template — identical content would
    // mean the loop sent one prompt three times.
    assert!(t.read("specs/demo/PRD.md").contains("Product Requirements Document"));
    assert!(t.read("specs/demo/Architecture.md").contains("Reliability"));
    assert!(t.read("specs/demo/API.md").contains("Endpoints"));

    let index = t.read("specs/demo/Spec-Index.md");
    assert!(index.contains("[PRD.md](PRD.md)"));

    // The handoff into refinement is what makes deep "deep", and the loop
    // itself emits it — addressed at the project directory this run wrote.
    assert!(
        stdout.contains(HANDOFF_TO_REFINEMENT),
        "deep mode must announce the refinement phase; stdout was:
{stdout}"
    );
}

// ---------------------------------------------------------------------------
// ah plan new
// ---------------------------------------------------------------------------

fn drive_plan_single(agent: &str) {
    require_ah!();
    let t = setup(agent, "plan-single.yaml");

    t.run_ah_ok(&[
        "plan",
        "new",
        "--only-agents",
        "--include",
        agent,
        "--directory",
        "specs/Public",
        "Add offline-first sync to the task manager",
    ]);

    // The filename comes from the documented inference rule: the leading verb
    // is stripped and stopwords dropped.
    let planned = "specs/Public/offline-first-sync-task-manager.milestones.org";
    assert!(
        t.exists(planned),
        "plan must land at the inferred path, not {planned}"
    );
    let plan = t.read(planned);
    assert!(plan.contains("** M0: Bootstrap"));
    assert!(plan.contains("** M1: Offline sync"));
    assert!(
        !plan.contains("```"),
        "a code fence must be stripped before writing"
    );
}

fn drive_plan_review(agent: &str) {
    require_ah!();
    let t = setup(agent, "plan-single.yaml");

    t.run_ah_ok(&[
        "plan",
        "new",
        "--only-agents",
        "--include",
        agent,
        "--output",
        "plan.milestones.org",
        "--review",
        "Add offline-first sync",
    ]);

    assert!(t.exists("plan.milestones.org"));
    // The review sits beside the plan with only the `.org` extension replaced.
    assert!(
        t.exists("plan.milestones.review.md"),
        "--review must write the feasibility review beside the plan"
    );
    assert!(t.read("plan.milestones.review.md").contains("Feasibility review"));
}

fn drive_plan_malformed(agent: &str) {
    require_ah!();
    let t = setup(agent, "plan-malformed.yaml");

    let (_, stderr, ok) = t.run_ah(&[
        "plan",
        "new",
        "--only-agents",
        "--include",
        agent,
        "--output",
        "plan.milestones.org",
        "Add offline-first sync",
    ]);

    // Reported, not rejected: discarding a long generation run over a missing
    // heading costs more than a file a human can repair.
    assert!(ok, "a structurally incomplete plan must not fail the run");
    assert!(
        t.exists("plan.milestones.org"),
        "the plan must still be written"
    );
    assert!(
        stderr.contains("Missing * Milestones section"),
        "the structural problem must be reported; stderr was:\n{stderr}"
    );
}

fn drive_plan_tracks(agent: &str) {
    require_ah!();
    let t = setup(agent, "plan-tracks.yaml");

    t.run_ah_ok(&[
        "plan",
        "new",
        "--only-agents",
        "--include",
        agent,
        "--output",
        "specs/plan.milestones.org",
        "--parallel-tracks",
        "--tracks",
        "backend,frontend",
        "Build the task manager",
    ]);

    assert!(t.exists("specs/backend.milestones.org"));
    assert!(t.exists("specs/frontend.milestones.org"));
    // Distinct content proves the per-track prompt suffix was threaded through.
    assert!(t.read("specs/backend.milestones.org").contains("Backend Plan"));
    assert!(t.read("specs/frontend.milestones.org").contains("Frontend Plan"));

    let master = t.read("specs/master.milestones.org");
    assert!(master.contains("** Backend Track"));
    assert!(master.contains("** Frontend Track"));
    assert!(master.contains("2 tracks"));
}

// ---------------------------------------------------------------------------
// ah research
// ---------------------------------------------------------------------------

fn drive_research_discovery(agent: &str) {
    require_ah!();
    let t = setup(agent, "research-discovery.yaml");

    t.run_ah_ok(&[
        "research",
        "--only-agents",
        "--include",
        agent,
        "--output-dir",
        "specs/features",
        "--iterations",
        "2",
        "Build a task manager with offline-first sync",
    ]);

    assert!(t.exists("specs/features/offline-first-sync.org"));
    assert!(t.exists("specs/features/audit-log.org"));
    assert!(t.exists("specs/features/Feature-Index.org"));
    // The expansion pass must have contributed.
    assert!(
        t.exists("specs/features/bulk-import.org"),
        "pass 2 must add its feature"
    );

    // Provenance survives into the catalog.
    assert!(t.read("specs/features/offline-first-sync.org").contains(":origin: developer"));
    let audit = t.read("specs/features/audit-log.org");
    assert!(audit.contains(":origin: agent"));
    assert!(audit.contains(":authoritative_proposal: true"));

    // The Tier-1 document sits at the spec ROOT and keeps the two halves apart.
    let ar = t.read("specs/Authoritative-Requirements.md");
    assert!(
        ar.contains("Offline-first sync"),
        "the developer feature is binding"
    );
    assert!(
        ar.contains("pending developer confirmation") && ar.contains("Audit Log"),
        "the agent proposal is listed but NOT as binding"
    );
}

fn drive_research_halt(agent: &str) {
    require_ah!();
    let t = setup(agent, "research-discovery.yaml");

    let stdout = t.run_ah_ok(&[
        "research",
        "--only-agents",
        "--include",
        agent,
        "--output-dir",
        "specs/features",
        "--iterations",
        "5",
        "Build a task manager",
    ]);

    // Pass 3 restates a known feature, so the loop must stop rather than burn
    // the remaining two passes.
    assert!(
        stdout.contains("No new features found"),
        "auto-halt must fire once a pass adds nothing; stdout was:\n{stdout}"
    );
    assert!(
        !stdout.contains("Pass 4/5"),
        "the loop must not run past the halt"
    );
}

// ---------------------------------------------------------------------------
// ah spec refine — routed to ah-lib; blocked on the scripted agent-SESSION seam
// ---------------------------------------------------------------------------

fn drive_spec_refine(agent: &str, loop_mode: &str) {
    require_ah!();
    let t = setup(agent, "spec-refine-converges.yaml");

    std::fs::create_dir_all(t.workspace().join("specs/demo")).unwrap();
    std::fs::write(
        t.workspace().join("specs/demo/Architecture.md"),
        "# Architecture\n\n## Reliability\n\n- Keep the first release simple.\n",
    )
    .unwrap();

    t.run_ah_ok(&[
        "spec",
        "refine",
        "--loop",
        loop_mode,
        "--only-agents",
        "--project-name",
        "demo",
        "--output-dir",
        "specs",
        "--reviewers",
        &format!("{agent}:alpha,{agent}:beta"),
        "--until-converged",
    ]);

    let ledger = t.read("specs/.spec-refinement/demo.milestones.org");
    assert!(
        ledger.contains(":convergence_verdict: converged"),
        "the campaign must reach the gate; ledger was:\n{ledger}"
    );
}

fn drive_spec_refine_rigid(agent: &str) {
    drive_spec_refine(agent, "rigid");
}
fn drive_spec_refine_smart(agent: &str) {
    drive_spec_refine(agent, "smart");
}
fn drive_spec_refine_agentic(agent: &str) {
    drive_spec_refine(agent, "agentic");
}

// ---------------------------------------------------------------------------
// ah implement — the milestone status transition
// ---------------------------------------------------------------------------

/// A plan whose single milestone is already satisfied, so the closure gate would
/// accept it. What the run is watched for is the transition INTO the work.
const IMPLEMENT_PLAN: &str = r#"#+TITLE: Probe

* Document
  :PROPERTIES:
  :next_steps: Begin M0
  :last_updated: 2026-08-15
  :current_milestone: M0
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Observe the milestone status transition
  :related_specs:
  :END:

  Context.

* Milestones

** M0: Bootstrap
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [x] Nothing to do

*** Verification
    - test_name: test_nothing
      description: nothing to run
      status: passed
"#;

/// `ah implement` routes through the workflow engine, opens a workflow task, and
/// moves the milestone from `planned` to `in_progress` before the first
/// implementer turn — on a real run, through the real binary.
///
/// It also PINS the reason the four implement modes have no scripted-agent
/// scenario: every phase of every mode is a spawned agent SESSION, and this
/// harness scripts the agent-CLI seam only, so the prompt trace comes back
/// empty. That emptiness is asserted rather than assumed, so if the session seam
/// ever starts arriving here, this test says so instead of quietly agreeing.
///
/// Not expanded over the agent matrix, deliberately: no prompt reaches an agent,
/// so five copies would assert the same thing five times. When M11 scripts the
/// session seam, the per-mode scenarios join the generated matrix and this test
/// is what tells them apart.
#[test]
fn implement_routes_through_the_engine_and_opens_the_milestone() {
    require_ah!();
    let t = setup("claude", "implement-milestone-status.yaml");

    std::fs::write(t.workspace().join("plan.milestones.org"), IMPLEMENT_PLAN)
        .expect("write the plan");

    // Run to completion rather than stopping at a marker: the run has to END for
    // its workflow task to be closed, and stopping it with a tree kill would take
    // the private daemon with it — leaving nothing to ask about the task.
    let (stdout, stderr, ok) = t.run_ah(&[
        "implement",
        "--file",
        "plan.milestones.org",
        "--loop",
        "rigid",
        "--agent",
        "claude",
    ]);

    assert!(
        stdout.replace('\\', "/").contains("loops/rigid/implement.js"),
        "`ah implement` must run on the workflow engine; stdout was:\n{stdout}"
    );
    // The phases are agent SESSIONS, and this harness does not script that seam,
    // so they fail — and the run must SAY it failed. A loop that reported success
    // over sessions that never ran would make the plan lie.
    assert!(
        !ok,
        "a run whose sessions all failed must not report success:\n{stdout}\n{stderr}"
    );

    let plan = t.read("plan.milestones.org");
    assert!(
        plan.contains(":status: in_progress"),
        "the loop must open the milestone before working on it; plan was:\n{plan}"
    );

    // A workflow run IS a unit of work, so it gets a task — the thing every ask
    // and sub-session it makes is booked against.
    let tasks = t.workflow_tasks();
    assert_eq!(
        tasks.len(),
        1,
        "the run should have opened exactly one workflow task: {tasks:#?}"
    );
    assert!(
        tasks[0].prompt.starts_with("ah exec implement"),
        "unexpected workflow task: {:#?}",
        tasks[0]
    );
    // Opening a task obliges the opener to end it, on EVERY path out — including
    // this one, where the run failed. Asserted through the CREDENTIAL rather than
    // through the listed status: `ensure_task_not_terminal` reads the task's own
    // stored status, which is what revokes the token, while the list response
    // reconciles a status from the task's sessions and so reports what those
    // sessions are doing rather than what the run recorded.
    assert!(
        !t.sdk_token_is_honoured(&tasks[0].id),
        "the finished run's task still honours SDK tokens; its credential outlives it \
         (listed status was {:?})",
        tasks[0].status
    );

    assert!(
        t.prompt_trace().is_empty(),
        "an implement phase reached the agent-CLI seam; the scenario for it is no \
         longer hypothetical and belongs in the generated matrix:\n{}",
        t.prompt_trace()
    );
}

/// A stand-in for what the Manager authors: it only reports the environment it
/// was handed, which is the part of the contract the engine owes it.
const AUTHORED_PROGRAM: &str = r#"console.log('AUTHORED PROGRAM RUNNING');
console.log('ah bin:', process.env.AH_BIN ? 'present' : 'MISSING');
console.log('sdk token:', process.env.AH_SDK_TOKEN ? 'present' : 'MISSING');
console.log('task id:', process.env.AH_TASK_ID ? 'present' : 'MISSING');
console.log('args:', process.argv.slice(2).join(' '));
"#;

/// A program of unknown provenance is REFUSED rather than run.
///
/// `.ah/task-loop.mjs` is an ordinary path in the workspace: a program committed
/// to the repository, or left behind by a different campaign, sits exactly
/// there — and `--loop program` runs whatever it finds with this run's live
/// task-scoped SDK credential. So an artifact the loop cannot show it authored
/// for THIS campaign does not run until the operator says so.
///
/// This is the same pre-authored entry point the environment test uses; the
/// difference is only whether the operator accepted it, which is the whole
/// property.
#[test]
fn program_mode_refuses_an_artifact_it_did_not_author() {
    require_ah!();
    let t = setup("claude", "implement-milestone-status.yaml");

    std::fs::write(t.workspace().join("plan.milestones.org"), IMPLEMENT_PLAN)
        .expect("write the plan");
    std::fs::create_dir_all(t.workspace().join(".ah")).expect("create .ah");
    std::fs::write(t.workspace().join(".ah/task-loop.mjs"), AUTHORED_PROGRAM)
        .expect("plant a foreign loop program");

    let (stdout, stderr, ok) = t.run_ah(&[
        "implement",
        "--file",
        "plan.milestones.org",
        "--loop",
        "program",
    ]);

    let combined = format!("{stdout}{stderr}");
    assert!(
        !ok,
        "a program with no provenance must not run:\n{combined}"
    );
    assert!(
        combined.contains("no provenance record"),
        "the refusal must say WHY the artifact was not trusted:\n{combined}"
    );
    // Refused means refused: the program did not run, so it printed nothing.
    assert!(
        !stdout.contains("AUTHORED PROGRAM RUNNING"),
        "the refused program ran anyway:\n{combined}"
    );
}

/// `--loop program` runs the authored loop as a first-class loop script.
///
/// The mode's whole shape is "the Manager authors a deterministic program, and
/// that program then runs". The authoring turn is an agent SESSION this harness
/// cannot script, so the artifact is pre-authored here and accepted explicitly
/// with `--allow-unverified-program` — which is the supported way to run a
/// hand-written program, and the only way to run one this campaign did not
/// author (see `program_mode_refuses_an_artifact_it_did_not_author`).
///
/// What is asserted is the half that has no other coverage: the engine runs the
/// authored program with the campaign environment already exported. Without
/// `AH_SDK_TOKEN` / `AH_TASK_ID` an authored program cannot reach the SDK at all,
/// and without `AH_BIN` it would shell out to whatever `ah` is on PATH — an older
/// installed one, in the case this variable exists for.
#[test]
fn program_mode_runs_the_authored_loop_with_the_campaign_environment() {
    require_ah!();
    let t = setup("claude", "implement-milestone-status.yaml");

    std::fs::write(t.workspace().join("plan.milestones.org"), IMPLEMENT_PLAN)
        .expect("write the plan");
    std::fs::create_dir_all(t.workspace().join(".ah")).expect("create .ah");
    std::fs::write(t.workspace().join(".ah/task-loop.mjs"), AUTHORED_PROGRAM)
        .expect("pre-author the loop program");

    let (stdout, stderr, ok) = t.run_ah(&[
        "implement",
        "--file",
        "plan.milestones.org",
        "--loop",
        "program",
        "--allow-unverified-program",
    ]);

    assert!(ok, "the authored program run failed:\n{stdout}\n{stderr}");
    assert!(
        stdout.contains("running an UNVERIFIED loop program")
            || stderr.contains("running an UNVERIFIED loop program"),
        "accepting an unverified program must be stated, not silent:\n{stdout}\n{stderr}"
    );
    // Whatever runs is printed first, and printed INDENTED — the engine reads a
    // loop's stdout for `@`-prefixed directives, so an unindented echo would let
    // a program's source issue directives before the program ran.
    assert!(
        stdout.contains("---- BEGIN LOOP PROGRAM ----"),
        "the program that ran must be in the run's own log:\n{stdout}"
    );
    assert!(
        stdout.contains("AUTHORED PROGRAM RUNNING"),
        "the engine must actually run the authored program:\n{stdout}"
    );
    for expected in ["ah bin: present", "sdk token: present", "task id: present"] {
        assert!(
            stdout.contains(expected),
            "the authored program was handed an incomplete environment ({expected}):\n{stdout}"
        );
    }
    // The selection the loop resolved travels to the program, so it works on the
    // milestones the operator asked for rather than re-deciding for itself.
    assert!(
        stdout.contains("--milestones=M0"),
        "the resolved selection must reach the authored program:\n{stdout}"
    );

    // Still no prompt at the agent-CLI seam: the authoring turn was skipped, and
    // nothing else in this mode reaches an agent binary.
    assert!(t.prompt_trace().is_empty(), "{}", t.prompt_trace());
}

// The generated loop-mode × agent matrix.
include!(concat!(env!("OUT_DIR"), "/loop_mode_matrix.rs"));
