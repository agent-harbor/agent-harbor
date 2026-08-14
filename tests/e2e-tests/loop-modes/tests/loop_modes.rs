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

use loop_modes_e2e::{LoopModeTest, ah_binary, daemon_supported};

/// Skip cleanly when this host cannot run the suite, rather than failing a
/// developer who ran this crate's tests directly.
///
/// Two preconditions. `ah` must be built. And the platform must support the
/// local daemon: every loop reaches providers through `POST /api/v1/ask`, which
/// is what keeps credentials out of the TypeScript, and the unified daemon is
/// `#[cfg(unix)]` — on Windows each test would otherwise sit out a two-minute
/// readiness timeout and report a failure that says nothing about the loops.
macro_rules! require_ah {
    () => {
        if ah_binary().is_none() {
            eprintln!("skipping: the `ah` binary has not been built");
            return;
        }
        if !daemon_supported() {
            eprintln!(
                "skipping: the local daemon the loops ask through is unix-only \
                 (`daemon::runtime::run_unified_server` is `#[cfg(unix)]`)"
            );
            return;
        }
    };
}

fn setup(agent: &str, scenario: &str) -> LoopModeTest {
    LoopModeTest::new(agent, scenario).expect("prepare loop-mode test")
}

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
}

fn drive_spec_new_deep(agent: &str) {
    require_ah!();
    let t = setup(agent, "spec-new-deep.yaml");

    // Deep is "generate THEN refine to the convergence gate". Only the first
    // half runs on the seam this harness scripts — the campaign it hands off to
    // orchestrates sub-sessions through the SDK, and is covered by the
    // `spec_refine_*` modes. So the child is bounded and generation asserted.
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
        stdout.contains("handing off to the refinement campaign"),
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
// ah spec refine — scenarios exist, the loops are not wired to ah-lib yet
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

// The generated loop-mode × agent matrix.
include!(concat!(env!("OUT_DIR"), "/loop_mode_matrix.rs"));
