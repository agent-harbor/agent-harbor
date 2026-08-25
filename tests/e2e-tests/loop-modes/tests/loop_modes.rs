// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Every loop mode, driven through the real `ah` binary and the REAL agent CLI,
//! once per supported agent.
//!
//! Only the LLM PROVIDER is mocked, by `llm-api-proxy test-server` loaded with
//! this crate's scenario files. Everything below that seam is the real thing:
//! the agent binary, its argv contract, its session files, the launcher that
//! resolves it — plus, as before, provider discovery, the ah-lib loop body,
//! prompt rendering from ah-lib templates, the file writes and the phase gates.
//!
//! The per-agent expansion is not ceremony: the five supported agents have five
//! different argv contracts AND two different API dialects, and a loop that had
//! become claude-shaped would pass a claude-only suite. So EVERY driver ends by
//! attributing the mock's request log to the CLIs that actually sent it
//! (`assert_only_the_named_agent_spoke`): a matrix that had collapsed back onto
//! one agent fails rather than passing five times, and so does a single mode
//! that runs its asks as the named agent and its sessions as the default one.

use loop_modes_e2e::LoopModeTest;

/// Skip — loudly — when this case's agent CLI (or `ah`, or the mock provider)
/// is not present on this host.
///
/// A skip is RECORDED rather than printed: `eprintln!` is disallowed here (see
/// specs/Public/Logging-Guidelines.md) precisely because a skip that only
/// reaches stderr is invisible to `just test-results`. The case never
/// substitutes a different agent — an `amp` case that quietly ran `claude`
/// would report coverage that does not exist.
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

use loop_modes_e2e::Seam;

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
    require_agent!(agent, Seam::Ask);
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

    // `specs/Public/<Project>/` — the layout `specs/Public/CLI.md` and
    // `ah-lib/specs/Feature-Catalog.md` describe, and which `--output-dir`
    // defaults to. It used to default to a bare `specs/`, so the suite landed
    // one directory away from every spec that said where it lived.
    assert!(
        t.exists("specs/Public/demo/Spec.md"),
        "quick mode must write Spec.md"
    );
    assert!(
        t.read("specs/Public/demo/Spec.md").contains("Task Manager Specification"),
        "the document must be what the agent returned"
    );

    // The Tier-1 document is part of every mode's core suite.
    let ar = t.read("specs/Public/demo/Authoritative-Requirements.md");
    assert!(ar.contains("# Authoritative Requirements"));
    assert!(
        ar.contains("> Build a task manager with offline-first sync"),
        "the developer's own words must be quoted verbatim"
    );

    // Quick "skips refinement entirely" — no index, no deep documents.
    assert!(!t.exists("specs/Public/demo/Spec-Index.md"));
    assert!(!t.exists("specs/Public/demo/PRD.md"));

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

    // The agent that answered was THIS agent, talking its own protocol to the
    // mocked provider — and it was the ONLY agent that answered.
    t.assert_only_the_named_agent_spoke();
}

fn drive_spec_new_deep(agent: &str) {
    require_agent!(agent, Seam::Ask);
    let t = setup(agent, "spec-new-deep.yaml");

    // Deep is "generate THEN refine to the convergence gate". Only the first
    // half runs on the seam this harness scripts — the campaign it hands off to
    // launches a supervising agent, and is covered by the `spec_refine_*`
    // modes. So the run is stopped at the hand-off line and generation is
    // asserted; the deadline is the backstop for a run that never gets there.
    //
    // The backstop is generous because it only ever bounds a run that is NOT
    // making progress: a run that reaches the hand-off is stopped the moment the
    // line appears, so a fast agent pays nothing for it. It was 25s, which is
    // three document-generating launches of `claude` but not of `gemini` — the
    // matrix then failed the slowest agent for being slow, with "deep mode must
    // write API.md" and a trace two prompts short, which reads like a loop that
    // skipped a document rather than a clock that ran out.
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
        120,
        Some(HANDOFF_TO_REFINEMENT),
    );

    for file in ["PRD.md", "Architecture.md", "API.md", "Spec-Index.md"] {
        assert!(
            t.exists(&format!("specs/Public/demo/{file}")),
            "deep mode must write {file}; prompts seen:
{}",
            t.prompt_trace()
        );
    }
    // Each document must come from ITS OWN template — identical content would
    // mean the loop sent one prompt three times.
    assert!(t.read("specs/Public/demo/PRD.md").contains("Product Requirements Document"));
    assert!(t.read("specs/Public/demo/Architecture.md").contains("Reliability"));
    assert!(t.read("specs/Public/demo/API.md").contains("Endpoints"));

    let index = t.read("specs/Public/demo/Spec-Index.md");
    assert!(index.contains("[PRD.md](PRD.md)"));

    // The handoff into refinement is what makes deep "deep", and the loop
    // itself emits it — addressed at the project directory this run wrote.
    assert!(
        stdout.contains(HANDOFF_TO_REFINEMENT),
        "deep mode must announce the refinement phase; stdout was:
{stdout}"
    );

    // …and it hands off to a campaign that runs THIS case's agent.
    //
    // M22. `assert_only_the_named_agent_spoke` below is the fence, but it can
    // only see an agent that actually spoke — and the campaign is stopped at the
    // hand-off, so whether its supervisor got far enough to send a request is a
    // race. For `claude` the fence could never see it at all, because the agent
    // the hand-off used to fall back to and the agent the case names are the
    // same word; that case passed while proving nothing, which is why the
    // milestone counts five failures rather than four.
    //
    // This assertion does not depend on the race or on the agent's name: the
    // loop states which agent it resolved for the campaign, and the case checks
    // it is its own. Before M22 the hand-off omitted `--agent` entirely
    // whenever the invocation had not spelled one — which is every case here —
    // and `agentic/spec-refine.ts` answered the omission with a hardcoded
    // `claude`.
    assert!(
        stdout.contains(&format!("Refinement campaign agent: {agent}")),
        "the refinement campaign must be handed `{agent}`, the agent this case names; \
         stdout was:\n{stdout}"
    );

    t.assert_only_the_named_agent_spoke();
}

// ---------------------------------------------------------------------------
// ah plan new
// ---------------------------------------------------------------------------

fn drive_plan_single(agent: &str) {
    require_agent!(agent, Seam::Ask);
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

    t.assert_only_the_named_agent_spoke();
}

fn drive_plan_review(agent: &str) {
    require_agent!(agent, Seam::Ask);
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

    t.assert_only_the_named_agent_spoke();
}

fn drive_plan_malformed(agent: &str) {
    require_agent!(agent, Seam::Ask);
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

    // Written, and reported — but NOT reported as a success.
    //
    // The two halves are separate promises and this case pins both. The file
    // survives, because discarding a long generation run over a missing heading
    // costs more than a file a human can repair, and the operator cannot repair
    // what was thrown away. What does NOT survive is the exit code: `ah plan`
    // gates its own output through `ah milestone check` — the same gate every
    // consumer of a plan runs before executing it — and a command that printed
    // a warning and exited 0 on a file its own linter rejects is a command
    // whose success means nothing. Before M31 this case asserted the opposite,
    // and it is the assertion that was wrong: `ok` was the ONLY thing standing
    // between a malformed plan and a campaign that reads it.
    assert!(
        !ok,
        "a plan `ah milestone check` refuses must not exit 0; stderr was:\n{stderr}"
    );
    assert!(
        t.exists("plan.milestones.org"),
        "the plan must still be written"
    );
    assert!(
        stderr.contains("Missing * Milestones section"),
        "the structural problem must be reported; stderr was:\n{stderr}"
    );
    assert!(
        stderr.contains("does not pass `ah milestone check`"),
        "the failure must name the gate that refused it, so the operator knows \
         what to re-run; stderr was:\n{stderr}"
    );

    t.assert_only_the_named_agent_spoke();
}

fn drive_plan_tracks(agent: &str) {
    require_agent!(agent, Seam::Ask);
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

    t.assert_only_the_named_agent_spoke();
}

// ---------------------------------------------------------------------------
// ah research
// ---------------------------------------------------------------------------

fn drive_research_discovery(agent: &str) {
    require_agent!(agent, Seam::Ask);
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

    // M30. Discovery is a SWEEP, and the catalog records whose sweep it was.
    // This scenario runs one provider, so the interesting claim is not the
    // count — it is that the run is attributable at all. A catalog that names
    // no provider cannot be told apart from one built by discarding three of
    // four answers, which is what this loop used to do.
    let sync = t.read("specs/features/offline-first-sync.org");
    assert!(
        sync.contains(&format!(":reported_by: {agent}")),
        "the feature must name the provider that reported it; file was:\n{sync}"
    );
    let index = t.read("specs/features/Feature-Index.org");
    assert!(
        index.contains("* Discovery Sweep") && index.contains("Providers asked: 1"),
        "the index must record the sweep; index was:\n{index}"
    );
    assert!(
        index.contains("No cross-provider contradictions were recorded."),
        "a sweep with nothing contradicted must SAY so, not stay silent; index was:\n{index}"
    );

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

    t.assert_only_the_named_agent_spoke();
}

fn drive_research_halt(agent: &str) {
    require_agent!(agent, Seam::Ask);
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

    t.assert_only_the_named_agent_spoke();
}

// ---------------------------------------------------------------------------
// ah spec refine
// ---------------------------------------------------------------------------

/// The document the campaign refines, and the one finding the scenario raises
/// about it. Small on purpose: the campaign's shape is what is under test, not
/// the size of the corpus.
const REFINEMENT_SUBJECT: &str =
    "# Architecture\n\n## Reliability\n\n- Keep the first release simple.\n";

fn setup_spec_refine(agent: &str) -> LoopModeTest {
    let t = setup(agent, "spec-refine-converges.yaml");
    std::fs::create_dir_all(t.workspace().join("specs/demo")).unwrap();
    std::fs::write(
        t.workspace().join("specs/demo/Architecture.md"),
        REFINEMENT_SUBJECT,
    )
    .unwrap();
    t
}

/// The campaign invocation, naming the agent BOTH ways it can be named.
///
/// `--reviewers <agent>:alpha,<agent>:beta` is the reviewer roster — one
/// provider per LENS, which is what the convergence gate counts — and it is the
/// only thing the fixed loops' ASK dispatches read. `--agent` is the campaign's
/// own agent: the supervisor in `agentic`, and the apply / voice-repair /
/// consolidation / heartbeat SESSIONS in the fixed loops.
///
/// Both are needed, and passing only the roster is what made four of the five
/// `spec_refine_agentic` cases vacuous: an agentic campaign makes no reviewer
/// asks at all — the supervisor is the whole run — so `--reviewers codex:alpha`
/// named codex nowhere the run could act on, the supervisor took the daemon's
/// default, and `loop_mode_spec_refine_agentic_codex` ran `claude` while
/// asserting nothing that could notice.
fn spec_refine_args<'a>(loop_mode: &'a str, agent: &'a str, reviewers: &'a str) -> Vec<&'a str> {
    vec![
        "spec",
        "refine",
        "--loop",
        loop_mode,
        "--only-agents",
        "--agent",
        agent,
        "--project-name",
        "demo",
        "--output-dir",
        "specs",
        "--reviewers",
        reviewers,
        "--until-converged",
    ]
}

/// A fixed-loop refinement campaign runs to the mechanical convergence gate.
///
/// Every step is real: the reviews, the frame challenge and the triages go out
/// over `ah ask`, the apply step is a spawned agent SESSION that edits the
/// document in place, the gutting floor and the voice lint run over what it
/// left, each round is checkpointed into git, and the verdict is re-read from
/// the durable ledger the native writer produced.
fn drive_spec_refine_fixed(agent: &str, loop_mode: &str) {
    require_agent!(agent, Seam::SessionEdit);
    let t = setup_spec_refine(agent);
    let reviewers = format!("{agent}:alpha,{agent}:beta");

    t.run_ah_ok(&spec_refine_args(loop_mode, agent, &reviewers));

    let ledger = t.read("specs/.spec-refinement/demo.milestones.org");
    assert!(
        ledger.contains(":convergence_verdict: converged"),
        "the campaign must reach the gate; ledger was:\n{ledger}"
    );

    // The convergence is the GATE's, reached over real rounds — not a verdict
    // any one round announced. The gate needs two clean rounds from two distinct
    // reviewers, so a campaign that converged must have recorded the unclean
    // rounds before them.
    assert!(
        ledger.contains(":convergence_verdict: needs_changes"),
        "convergence must be REACHED, not declared on the first round; ledger was:\n{ledger}"
    );

    // The apply session actually edited the document, and edited it in place:
    // the original line survives and the finding's requirement is beside it.
    let refined = t.read("specs/demo/Architecture.md");
    assert!(
        refined.contains("Keep the first release simple."),
        "the apply step must EDIT the document, not replace it:\n{refined}"
    );
    assert!(
        refined.contains("retry budget"),
        "the accepted finding must be applied to the document:\n{refined}"
    );

    // Delivery is `commit` by default, so each applying round is a checkpoint in
    // the repository rather than an uncommitted edit.
    let log = std::process::Command::new("git")
        .args(["log", "--oneline"])
        .current_dir(t.workspace())
        .output()
        .expect("read the workspace's git log");
    let log = String::from_utf8_lossy(&log.stdout);
    assert!(
        log.contains("spec(refine): checkpoint round 1 for full-spec"),
        "each applying round must be checkpointed; git log was:\n{log}"
    );

    t.assert_only_the_named_agent_spoke();
}

// Each wrapper declares its own requirement rather than inheriting the shared
// driver's. A skip is RECORDED under `module_path!()::line!()`, so two modes
// that skipped from the same line inside `drive_spec_refine_fixed` recorded one
// id between them and `just test-results` reported one skip where there were
// two. The gap has to be countable per case, not per code path — that is what
// makes "16 of 17 modes skipped for this agent" a claim anyone can check.
fn drive_spec_refine_rigid(agent: &str) {
    require_agent!(agent, Seam::SessionEdit);
    drive_spec_refine_fixed(agent, "rigid");
}
fn drive_spec_refine_smart(agent: &str) {
    require_agent!(agent, Seam::SessionEdit);
    drive_spec_refine_fixed(agent, "smart");
}

/// `--loop agentic` hands the campaign to a supervising agent, and a clean exit
/// from that agent ends it.
///
/// This mode asserts a different property from the fixed loops, and the reason
/// is the mode's own definition rather than a gap in the harness. `agentic` has
/// NO fixed loop and no completion probe: the supervisor reads the suite,
/// decides every step live, and ends its own turn when it judges the critical
/// findings exhausted. A scripted stand-in cannot reproduce that judgement, and
/// one that instead ran the rigid sub-tools until the ledger said `converged`
/// would report convergence whatever the agentic hand-off did — a test that
/// cannot fail for the reason it exists.
///
/// So what is asserted here is what this mode actually owns end to end:
///
/// 1. the canonical playbook reaches the supervising AGENT, rendered with this
///    campaign's own variables — the hand-off from `ah spec refine` through
///    `ah exec`, the ah-lib loop, `@launch-supervisor` and the watchdog, all of
///    it real;
/// 2. the supervisor's clean exit ENDS the campaign. The watchdog is pure
///    crash-resume in this mode (`maxRelaunches` is a crash budget, not an
///    iteration count), so a supervisor that said it was done must not be
///    launched again.
fn drive_spec_refine_agentic(agent: &str) {
    require_agent!(agent, Seam::Ask);
    let t = setup_spec_refine(agent);
    let reviewers = format!("{agent}:alpha,{agent}:beta");

    t.run_ah_ok(&spec_refine_args("agentic", agent, &reviewers));

    let trace = t.prompt_trace();
    assert!(
        trace.contains("You are the supervising agent for a spec-refinement campaign"),
        "the campaign must hand the canonical playbook to a supervising agent; prompts seen:\n{trace}"
    );
    // Rendered with THIS campaign's variables, not left as a template. The
    // ledger path is the one the run created, and the project name is the one
    // the operator asked for.
    let ledger_path = t.workspace().join("specs/.spec-refinement/demo.milestones.org");
    assert!(
        trace.contains("project `demo`"),
        "the playbook must be rendered with the campaign's project; prompts seen:\n{trace}"
    );
    // Separators are normalised on both sides before comparing: the loop
    // resolves the ledger with `path.resolve`, which on Windows yields a
    // `\\?\`-prefixed path with backslashes. Which spelling the platform
    // produced is not the property under test; naming the run's own ledger is.
    let slashes = |path: &str| path.replace('\\', "/");
    assert!(
        slashes(&trace).contains(&slashes(&ledger_path.display().to_string())),
        "the playbook must name the ledger this run created ({}); prompts seen:\n{trace}",
        ledger_path.display()
    );
    assert!(
        !trace.contains("${project_name}") && !trace.contains("${milestone_file_path}"),
        "the playbook reached the agent with placeholders unsubstituted:\n{trace}"
    );

    // The supervisor ran ONCE. A relaunch would append a second copy of the same
    // playbook to the trace, which is how a watchdog that ignored a clean exit
    // would show up here.
    assert_eq!(
        trace
            .matches("You are the supervising agent for a spec-refinement campaign")
            .count(),
        1,
        "a supervisor that ended its turn cleanly must not be relaunched; prompts seen:\n{trace}"
    );

    // The campaign still bootstrapped its durable ledger before handing over —
    // the supervisor is given a file that exists, not one it has to invent.
    assert!(
        t.exists("specs/.spec-refinement/demo.milestones.org"),
        "the campaign must create the ledger it hands the supervisor"
    );

    t.assert_only_the_named_agent_spoke();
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

/// `ah implement --loop rigid|smart` drives a milestone to closure, through the
/// real binary, with every phase scripted at the agent seam.
///
/// Every phase of `ah implement` is a spawned agent SESSION rather than an
/// `ah ask` dispatch, so this whole driver exists only because the harness pins
/// the SESSION seam's agent too. What runs unmodified is everything else: the
/// engine hand-off, the ah-lib loop body, the prompt rendering, the milestone
/// writer, the reviewer fan-out and — the part no scenario can talk its way
/// past — `ah milestone complete`'s integrity gate.
fn drive_implement_fixed(agent: &str, loop_mode: &str) -> String {
    require_agent!(agent, Seam::SessionEdit);
    let t = setup(agent, "implement-campaign.yaml");
    std::fs::write(t.workspace().join("plan.milestones.org"), IMPLEMENT_PLAN)
        .expect("write the plan");

    let (stdout, stderr, ok) = t.run_ah(&[
        "implement",
        "--file",
        "plan.milestones.org",
        "--loop",
        loop_mode,
        "--agent",
        agent,
    ]);
    let trace = t.prompt_trace();
    assert!(
        ok,
        "the campaign must close the milestone:\n{stdout}\n{stderr}\n--- prompts seen ---\n{trace}"
    );

    assert!(
        stdout.replace('\\', "/").contains(&format!("loops/{loop_mode}/implement.js")),
        "`ah implement --loop {loop_mode}` must run ITS OWN loop script; stdout was:\n{stdout}"
    );

    // Each fixed phase reached the agent, and the reviewers went out as TWO
    // independent lenses rather than one prompt sent twice.
    for phase in [
        "Implement milestone M0",
        "Coordinate milestone M0",
        // M33: the reviewer prompt is now the Shared Review Harness with the
        // milestone lens as its role section, so what identifies the review
        // phase is its target line rather than a milestone-only header.
        "**Review target:** milestone M0",
        "You are the supervisor for milestone M0",
    ] {
        assert!(
            trace.contains(phase),
            "the {phase:?} phase never reached the agent; prompts seen:\n{trace}"
        );
    }
    assert!(
        trace.contains("correctness and completeness")
            && trace.contains("design, risk and maintainability"),
        "both reviewer lenses must be dispatched; prompts seen:\n{trace}"
    );

    // The implementation session ran IN the workspace, with the tools to change
    // it — a phase that only answered would leave nothing behind.
    assert!(
        t.exists(".ah/implementer-was-here.txt"),
        "the implementation session must run in the workspace"
    );

    // The supervisor's first decision was `CONTINUE`, so the loop went round
    // again instead of closing on the first pass.
    assert!(
        stdout.contains("supervisor: CONTINUE") && stdout.contains("supervisor: COMPLETE"),
        "the iteration loop must run past a CONTINUE; stdout was:\n{stdout}"
    );

    // Closure is the GATE's, not the supervisor's: `COMPLETE` is a
    // recommendation and `ah milestone complete` runs `ah lint` plus the
    // milestone-check gates before it writes anything.
    let plan = t.read("plan.milestones.org");
    assert!(
        plan.contains(":status: completed"),
        "the milestone must close through the integrity gate; plan was:\n{plan}"
    );
    assert!(
        stdout.contains("closed through the integrity gate"),
        "closure must run through the boundary gate; stdout was:\n{stdout}"
    );
    // M32: and the boundary command is `ah review milestone`, not
    // `ah milestone complete`. The two run the same check-then-close logic, so
    // nothing above can tell them apart — this banner is `ah review milestone`'s
    // own, echoed by the loop, and it is the only thing in the run that says
    // which of the two spellings the fixed loops actually use. The agentic mode
    // has always used `ah review milestone` (its prompt says so); before M32 the
    // fixed loops used the other one, which is one transition with two entrances.
    assert!(
        stdout.contains("Reviewing milestone M0 (integrity + completion gate)"),
        "the milestone boundary must go through `ah review milestone`; stdout was:\n{stdout}"
    );

    // A workflow run IS a unit of work, so it gets a task — the thing every ask
    // and sub-session it makes is booked against — and the run that opened it
    // must end it, which is what revokes the task-scoped SDK credential.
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
    // Asserted through the CREDENTIAL rather than through the listed status:
    // `ensure_task_not_terminal` reads the task's own stored status, which is
    // what revokes the token, while the list response reconciles a status from
    // the task's sessions and so reports what those sessions are doing rather
    // than what the run recorded.
    assert!(
        !t.sdk_token_is_honoured(&tasks[0].id),
        "the finished run's task still honours SDK tokens; its credential outlives it \
         (listed status was {:?})",
        tasks[0].status
    );

    t.assert_only_the_named_agent_spoke();

    trace
}

/// `--loop rigid` runs the fixed body with NOTHING injected between iterations.
///
/// The absence is asserted, not assumed: it is the whole difference from smart,
/// and a rigid loop that had grown a Manager would otherwise pass both drivers.
fn drive_implement_rigid(agent: &str) {
    // Skipped HERE as well as inside `drive_implement_fixed`: an unbuilt `ah`
    // makes that helper return an empty trace, and a driver that then asserted
    // over the empty trace would report a heartbeat regression on a host that
    // never ran the loop at all.
    require_agent!(agent, Seam::SessionEdit);
    let trace = drive_implement_fixed(agent, "rigid");
    assert!(
        !trace.contains("# Milestone Campaign Heartbeat"),
        "rigid injects nothing between iterations; prompts seen:\n{trace}"
    );
}

/// `--loop smart` is the same fixed body plus a Manager heartbeat between
/// iterations.
///
/// The shared body is asserted by `drive_implement_fixed`; what smart adds is
/// asserted here, over the SAME run, so a heartbeat that stopped firing fails as
/// itself rather than as "rigid and smart both still pass".
fn drive_implement_smart(agent: &str) {
    // See `drive_implement_rigid`: without this, an unbuilt `ah` FAILS the smart
    // drivers — the empty trace carries no heartbeat — instead of skipping them.
    require_agent!(agent, Seam::SessionEdit);
    let trace = drive_implement_fixed(agent, "smart");
    assert!(
        trace.contains("# Milestone Campaign Heartbeat"),
        "smart must ask the Manager between iterations; prompts seen:\n{trace}"
    );
    assert!(
        !trace.contains("You are the supervising agent for a milestone-implementation campaign"),
        "smart is a FIXED loop with a Manager, not a supervising-agent campaign; \
         prompts seen:\n{trace}"
    );
}

/// `--loop agentic` hands the campaign to a supervising agent, and a clean exit
/// from that agent ends it.
///
/// The same reasoning as `drive_spec_refine_agentic`: this mode has no fixed
/// loop, so a scripted stand-in cannot honestly drive the campaign, and one that
/// closed the milestone with the rigid sub-tools would pass whatever the agentic
/// hand-off did. What is asserted is the hand-off and the exit contract.
fn drive_implement_agentic(agent: &str) {
    require_agent!(agent, Seam::Ask);
    let t = setup(agent, "implement-campaign.yaml");
    std::fs::write(t.workspace().join("plan.milestones.org"), IMPLEMENT_PLAN)
        .expect("write the plan");

    let (stdout, stderr, ok) = t.run_ah(&[
        "implement",
        "--file",
        "plan.milestones.org",
        "--loop",
        "agentic",
        "--agent",
        agent,
    ]);
    let trace = t.prompt_trace();
    assert!(ok, "{stdout}\n{stderr}\n--- prompts seen ---\n{trace}");

    assert!(
        stdout.replace('\\', "/").contains("loops/agentic/implement.js"),
        "`ah implement --loop agentic` must run its own loop script; stdout was:\n{stdout}"
    );
    assert!(
        trace.contains("You are the supervising agent for a milestone-implementation campaign"),
        "the campaign must hand the canonical playbook to a supervising agent; prompts seen:\n{trace}"
    );
    // Rendered with THIS campaign's variables rather than left as a template.
    let plan_path = t.workspace().join("plan.milestones.org");
    let slashes = |path: &str| path.replace('\\', "/");
    assert!(
        slashes(&trace).contains(&slashes(&plan_path.display().to_string())),
        "the playbook must name the plan this run was given ({}); prompts seen:\n{trace}",
        plan_path.display()
    );
    assert!(
        !trace.contains("${milestone_file_path}") && !trace.contains("${workspace}"),
        "the playbook reached the agent with placeholders unsubstituted:\n{trace}"
    );
    // The supervisor ran ONCE: a watchdog that ignored a clean exit would put a
    // second copy of the same playbook in the trace.
    assert_eq!(
        trace
            .matches("You are the supervising agent for a milestone-implementation campaign")
            .count(),
        1,
        "a supervisor that ended its turn cleanly must not be relaunched; prompts seen:\n{trace}"
    );

    t.assert_only_the_named_agent_spoke();
}

/// `--loop program` has the Manager AUTHOR the loop, then runs what it wrote.
///
/// The authoring turn is a session, so before M11 this mode could only be tested
/// from a pre-authored artifact — which is still covered, for the environment
/// contract, by `program_mode_runs_the_authored_loop_with_the_campaign_environment`.
/// Here the Manager writes the program for real, the loop records its provenance,
/// and the engine runs it: the whole seam, end to end.
fn drive_implement_program(agent: &str) {
    require_agent!(agent, Seam::SessionEdit);
    let t = setup(agent, "implement-campaign.yaml");
    std::fs::write(t.workspace().join("plan.milestones.org"), IMPLEMENT_PLAN)
        .expect("write the plan");

    let (stdout, stderr, ok) = t.run_ah(&[
        "implement",
        "--file",
        "plan.milestones.org",
        "--loop",
        "program",
        "--agent",
        agent,
    ]);
    let trace = t.prompt_trace();
    assert!(ok, "{stdout}\n{stderr}\n--- prompts seen ---\n{trace}");

    assert!(
        trace.contains("# Author the loop program (Transparent Mode)"),
        "the Manager's authoring turn must reach the agent; prompts seen:\n{trace}"
    );
    // The artifact is PERSISTED, not piped — the mode exists so a human can read
    // what the Manager wrote — and its provenance is recorded before it runs, so
    // a later run can tell it apart from a file of unknown origin.
    assert!(
        t.exists(".ah/program-authoring/task-loop.mjs"),
        "the authored program must be persisted where a human can read it"
    );
    assert!(
        t.exists(".ah/program-authoring/task-loop.provenance.json"),
        "the loop must record what it authored, and for which campaign"
    );
    assert!(
        t.read(".ah/program-authoring/task-loop.provenance.json")
            .contains("plan.milestones.org"),
        "the provenance record must name the campaign the program was authored for"
    );
    // Authored, therefore trusted: no `--allow-unverified-program` was passed and
    // none was needed.
    assert!(
        !stdout.contains("running an UNVERIFIED loop program"),
        "a program this campaign authored must not need accepting:\n{stdout}"
    );

    // …and then it RAN, as a first-class loop script under the engine.
    assert!(
        stdout.contains("---- BEGIN LOOP PROGRAM ----"),
        "the program that ran must be in the run's own log:\n{stdout}"
    );
    assert!(
        stdout.contains("AUTHORED PROGRAM RUNNING"),
        "the engine must run the program the Manager authored:\n{stdout}"
    );
    let plan = t.read("plan.milestones.org");
    assert!(
        plan.contains(":status: completed"),
        "the authored program must drive the milestone through the closure gate; plan was:\n{plan}"
    );

    t.assert_only_the_named_agent_spoke();
}

/// A campaign that never earns closure FAILS, rather than reporting success over
/// work that did not happen.
///
/// The supervisor here only ever says `CONTINUE`, so the iteration budget runs
/// out with the milestone still open. Before M11 this property was asserted by
/// accident — every session failed, so every run failed — which stopped being a
/// test the moment the sessions started working. It is asserted deliberately now.
///
/// Not expanded over the agent matrix: it is a property of the loop's own
/// bookkeeping, and the per-agent seam is covered by the modes above.
#[test]
fn a_milestone_that_never_closes_fails_the_run_and_stays_open() {
    require_agent!("claude", Seam::SessionEdit);
    let t = setup("claude", "implement-never-closes.yaml");
    std::fs::write(t.workspace().join("plan.milestones.org"), IMPLEMENT_PLAN)
        .expect("write the plan");

    let (stdout, stderr, ok) = t.run_ah(&[
        "implement",
        "--file",
        "plan.milestones.org",
        "--loop",
        "rigid",
        "--agent",
        "claude",
        "--max-retries",
        "2",
    ]);

    let combined = format!("{stdout}{stderr}");
    assert!(
        !ok,
        "a milestone that did not close must fail the run:\n{combined}"
    );
    assert!(
        combined.contains("did not close after"),
        "the failure must say what did not happen:\n{combined}"
    );
    let plan = t.read("plan.milestones.org");
    assert!(
        plan.contains(":status: in_progress") && !plan.contains(":status: completed"),
        "an unclosed milestone must stay open; plan was:\n{plan}"
    );

    t.assert_only_the_named_agent_spoke();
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
/// `.ah/program-authoring/task-loop.mjs` is an ordinary path in the workspace: a
/// program committed to the repository, or left behind by a different campaign, sits exactly
/// there — and `--loop program` runs whatever it finds with this run's live
/// task-scoped SDK credential. So an artifact the loop cannot show it authored
/// for THIS campaign does not run until the operator says so.
///
/// This is the same pre-authored entry point the environment test uses; the
/// difference is only whether the operator accepted it, which is the whole
/// property.
#[test]
fn program_mode_refuses_an_artifact_it_did_not_author() {
    require_agent!("claude", Seam::Ask);
    let t = setup("claude", "implement-milestone-status.yaml");

    std::fs::write(t.workspace().join("plan.milestones.org"), IMPLEMENT_PLAN)
        .expect("write the plan");
    std::fs::create_dir_all(t.workspace().join(".ah/program-authoring"))
        .expect("create the authoring workspace");
    std::fs::write(
        t.workspace().join(".ah/program-authoring/task-loop.mjs"),
        AUTHORED_PROGRAM,
    )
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
    require_agent!("claude", Seam::Ask);
    let t = setup("claude", "implement-milestone-status.yaml");

    std::fs::write(t.workspace().join("plan.milestones.org"), IMPLEMENT_PLAN)
        .expect("write the plan");
    std::fs::create_dir_all(t.workspace().join(".ah/program-authoring"))
        .expect("create the authoring workspace");
    std::fs::write(
        t.workspace().join(".ah/program-authoring/task-loop.mjs"),
        AUTHORED_PROGRAM,
    )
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

/// Run `git` in a workspace and hand back its status and stdout.
fn git_in(workspace: &std::path::Path, args: &[&str]) -> (bool, String) {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(workspace)
        .output()
        .expect("run git in the workspace");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).to_string(),
    )
}

/// SECURITY: the authored program is a run artifact, not a repository file.
///
/// Two failures, and the second is the one M11 found in this mode. A generated
/// program that git would carry becomes a program every later checkout of that
/// repository runs — with THAT run's task-scoped credential, because the loop
/// hands whatever is at the path the live environment. And a program holding a
/// credential of its own leaves it on disk long after the run that minted it.
///
/// The discriminating half is the ignore rule. A bare `git init` — which is what
/// this harness makes, because it is what a real repository looks like before it
/// has heard of this tool — ignores nothing, so before the authoring workspace
/// wrote its own `.gitignore` the artifact was an untracked file one `git add -A`
/// away from the repository. Refusing such a repository would have been correct
/// and useless; writing the rule is the fix, and this is what asserts it.
#[test]
fn the_authored_program_is_not_a_repository_file_and_carries_no_credential() {
    require_agent!("claude", Seam::Ask);
    let t = setup("claude", "implement-milestone-status.yaml");

    std::fs::write(t.workspace().join("plan.milestones.org"), IMPLEMENT_PLAN)
        .expect("write the plan");
    std::fs::create_dir_all(t.workspace().join(".ah/program-authoring"))
        .expect("create the authoring workspace");
    std::fs::write(
        t.workspace().join(".ah/program-authoring/task-loop.mjs"),
        AUTHORED_PROGRAM,
    )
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

    let artifact_rel = ".ah/program-authoring/task-loop.mjs";
    let (ignored, _) = git_in(
        t.workspace(),
        &["check-ignore", "--quiet", "--", artifact_rel],
    );
    assert!(
        ignored,
        "the authored program must be unrepresentable in a commit; \
         `git check-ignore` did not claim {artifact_rel}"
    );
    let (_, tracked) = git_in(t.workspace(), &["ls-files", "--", ".ah/program-authoring"]);
    assert!(
        tracked.trim().is_empty(),
        "nothing under the authoring workspace may be tracked; git listed:\n{tracked}"
    );
    let (_, dirty) = git_in(
        t.workspace(),
        &["status", "--porcelain", "--", ".ah/program-authoring"],
    );
    assert!(
        dirty.trim().is_empty(),
        "the authoring workspace must not show up as a repository change; git said:\n{dirty}"
    );

    // …and no credential in the file itself. The names are expected — a program
    // is supposed to read them from the environment — so this looks for the
    // VALUES' shapes: the SDK token is a JWT, and the API key an `ahk_` string.
    let program = t.read(artifact_rel);
    assert!(
        !program.contains("eyJ") && !program.contains("ahk_"),
        "the authored program carries what looks like a credential:\n{program}"
    );
    assert!(
        program.contains("process.env.AH_SDK_TOKEN"),
        "…and it must still READ the credential from the environment:\n{program}"
    );
}

/// A two-milestone plan of deliberately unequal cost.
///
/// Unequal is the point: it is the input under which a barrier between the
/// stages costs something, and therefore the input under which "the authored
/// program pipelines" is a claim rather than a coincidence.
const IMPLEMENT_PLAN_TWO: &str = r#"#+TITLE: Probe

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

** M1: Follow-up
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [x] Nothing to do either

*** Verification
    - test_name: test_nothing_again
      description: nothing to run
      status: passed
"#;

/// The graph the authored program submitted, as the SERVER persisted it.
///
/// Read off `.ah/graph/graph.json` rather than off the program's own output.
/// The scenario supplies the program's source, so anything the program PRINTS is
/// this repository's text read back to itself; what the server wrote after
/// validating and accepting the plan is not
/// (`E2E-Orchestration-SDK-Testing-Design.md` §"The assertion surface").
fn submitted_graph(t: &LoopModeTest) -> serde_json::Value {
    let raw = t.read(".ah/graph/graph.json");
    serde_json::from_str::<serde_json::Value>(&raw).expect("the persisted graph must be JSON")
}

/// `--loop program` on a task that matches a shipped loop: the loop is CHOSEN
/// and adapted, its plan is a graph, and the graph pipelines.
///
/// Four properties of M18, each asserted on an artifact rather than on prose:
///
/// 1. **A shipped loop was chosen or adapted, not reimplemented.** Asserted on
///    the authored program's content — it names the loop it came from.
/// 2. **It calls only endpoints that exist.** Asserted by the call SUCCEEDING:
///    `sdk.putGraph` against a route that is not there throws, the program exits
///    non-zero, and the run fails. There is no retry to hide it behind, which is
///    the shape the raw-HTTP prompt used to produce.
/// 3. **It pipelines rather than barriering.** Asserted on the persisted graph's
///    EDGES: each review depends on its own implementation and on nothing else.
///    A barrier is the same node set with a different edge set, so the node list
///    alone would not tell the two apart.
/// 4. **Verifiers are prompted to REFUTE.** Asserted on the reviewer nodes'
///    prompts as the server stored them. N confirming verifiers look like rigor
///    and are nearly uninformative, which is why this is a test and not a
///    prompt line.
///
/// …and the false-import rule in its concrete form: the implementation node
/// pushes a commit, so it must NOT carry `onFailure: retry`. The mistake is
/// invisible until the second push.
#[test]
fn program_mode_authors_a_pipelined_graph_that_refutes() {
    require_agent!("claude", Seam::SessionEdit);
    let t = setup("claude", "implement-program-graph.yaml");
    std::fs::write(
        t.workspace().join("plan.milestones.org"),
        IMPLEMENT_PLAN_TWO,
    )
    .expect("write the plan");

    let (stdout, stderr, ok) = t.run_ah(&[
        "implement",
        "--file",
        "plan.milestones.org",
        "--loop",
        "program",
        "--agent",
        "claude",
    ]);
    let trace = t.prompt_trace();
    assert!(ok, "{stdout}\n{stderr}\n--- prompts seen ---\n{trace}");

    // 1. The Manager was handed the shipped loops and used one.
    let program = t.read(".ah/program-authoring/task-loop.mjs");
    assert!(
        program.contains("loops/milestone-execution.ts"),
        "the authored program must name the shipped loop it adapted:\n{program}"
    );
    // The typed package, not a URL and a bearer token. A program written against
    // raw HTTP is the one that invents routes.
    assert!(
        program.contains("from '@agent-harbor/sdk'"),
        "the authored program must import the typed SDK:\n{program}"
    );
    assert!(
        !program.contains("AH_SDK_BASE_URL"),
        "an authored program hand-rolling HTTP against the base URL is the defect \
         M18 exists to fix:\n{program}"
    );

    // 2. Every SDK call it made reached a route that exists. `putGraph` is the
    //    one that would 404; the program does not catch, so a missing route is a
    //    failed run rather than a retry.
    assert!(
        stdout.contains("SUBMITTED GRAPH with 4 nodes"),
        "the authored program's graph must have reached the server:\n{stdout}"
    );
    assert!(
        t.exists(".ah/graph/graph.json"),
        "the server must have persisted the submitted plan"
    );

    let document = submitted_graph(&t);
    let nodes = document["graph"]["nodes"].as_array().expect("the plan's node list");
    let by_id = |id: &str| -> serde_json::Value {
        nodes
            .iter()
            .find(|n| n["id"] == id)
            .unwrap_or_else(|| panic!("no node {id} in {document:#}"))
            .clone()
    };
    // The width came from the PLAN, not from the scenario: two milestones, two
    // stages, four nodes.
    assert_eq!(nodes.len(), 4, "graph was {document:#}");

    // 3. The edges. Each review depends on its own implementation and nothing
    //    else — under a barrier every review would depend on every
    //    implementation, and M0's review would wait for M1's.
    for milestone in ["M0", "M1"] {
        let review = by_id(&format!("review-{milestone}"));
        let depends: Vec<&str> = review["dependsOn"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(
            depends,
            vec![format!("impl-{milestone}")],
            "review-{milestone} must depend on its own implementation and nothing else; \
             graph was {document:#}"
        );
    }
    for node in nodes {
        let depends = node["dependsOn"].as_array().unwrap();
        let implementation_deps =
            depends.iter().filter(|d| d.as_str().unwrap().starts_with("impl-")).count();
        assert!(
            implementation_deps <= 1,
            "node {} joins on {implementation_deps} implementations — that is the barrier: \
             {document:#}",
            node["id"]
        );
    }

    // 4. The verifiers were told to refute, not to confirm.
    for milestone in ["M0", "M1"] {
        let prompt = by_id(&format!("review-{milestone}"))["prompt"].as_str().unwrap().to_string();
        assert!(
            prompt.contains("Refute"),
            "review-{milestone} must be prompted to refute; its prompt was:\n{prompt}"
        );
        assert!(
            prompt.contains("Do not confirm"),
            "…and told explicitly not to confirm; its prompt was:\n{prompt}"
        );
    }

    // The false import, in the form that is invisible until the second push.
    for milestone in ["M0", "M1"] {
        let implementation = by_id(&format!("impl-{milestone}"));
        assert_ne!(
            implementation["onFailure"], "retry",
            "impl-{milestone} pushes a commit, so a retry pushes it twice: {document:#}"
        );
        // And its counterpart: a node whose only output is its result MAY retry,
        // so the rule read as "never retry" would be the wrong lesson.
        assert_eq!(
            by_id(&format!("review-{milestone}"))["onFailure"],
            "retry",
            "a review produces only its result and is the case retry is FOR: {document:#}"
        );
    }

    let plan = t.read("plan.milestones.org");
    assert_eq!(
        plan.matches(":status: completed").count(),
        2,
        "both milestones must go through the closure gate; plan was:\n{plan}"
    );

    t.assert_only_the_named_agent_spoke();
}

// ---------------------------------------------------------------------------
// ah design
// ---------------------------------------------------------------------------

/// The two style directions the design campaign explores.
///
/// Two rather than the default four: the campaign runs one session per style
/// concurrently and then iterates each one, so the count is what the test costs.
/// Two is the smallest number that still makes it a competition, and the styles
/// are named explicitly so the scenario can score each concept on its own curve.
const DESIGN_STYLES: [&str; 2] = ["Minimalist", "Brutalist"];

/// `ah design --loop rigid` explores concepts concurrently, iterates each one to
/// the score bar, and hands the live previews to the developer.
///
/// Every phase is a spawned agent SESSION. The campaign ends at the hand-off
/// rather than at a finished asset, and deliberately: selection is the
/// developer's, `sdk.feedback.ask` QUEUES the request rather than blocking on an
/// answer, and an unattended run therefore stops with the previews on disk. That
/// end state is asserted, so a loop that started finalizing a concept nobody
/// chose would fail here.
fn drive_design_rigid(agent: &str) {
    require_agent!(agent, Seam::SessionEdit);
    let t = setup(agent, "design-logo.yaml");

    let (stdout, stderr, ok) = t.run_ah(&[
        "design",
        "--loop",
        "rigid",
        "--agent",
        agent,
        "--styles",
        DESIGN_STYLES[0],
        "--styles",
        DESIGN_STYLES[1],
        "--max-rounds",
        "3",
        "--score-threshold",
        "8",
        "--content-dir",
        "previews",
        "logo",
        "A mark for a task manager",
    ]);
    let trace = t.prompt_trace();
    assert!(ok, "{stdout}\n{stderr}\n--- prompts seen ---\n{trace}");

    // Phase 1 — one exploration per style, and the styles were kept apart: a
    // loop that sent one prompt twice would put the same direction in both.
    for style in DESIGN_STYLES {
        assert!(
            trace.contains(&format!("Your assigned direction: {style}")),
            "the {style} direction was never explored; prompts seen:\n{trace}"
        );
    }
    for concept in ["previews/minimalist", "previews/brutalist"] {
        assert!(
            t.exists(&format!("{concept}/logo.svg")),
            "the {concept} exploration must produce the target's required artifacts"
        );
        assert!(t.exists(&format!("{concept}/preview.html")));
        // Phase 2 — the first review scored below the bar, so the concept was
        // refined and reviewed again rather than shipped at 6/8.
        assert!(
            t.exists(&format!("{concept}/refined.txt")),
            "a concept below the bar must be refined; prompts seen:\n{trace}"
        );
        assert!(
            t.exists(&format!("{concept}/review.json")),
            "the reviewer must leave its verdict where the loop reads it"
        );
    }
    assert!(
        stdout.contains("6/8") && stdout.contains("9/8"),
        "the loop must report each round's score as the reviewer gave it; stdout was:\n{stdout}"
    );

    // Phase 3 — the previews go to the developer, and the run STOPS there
    // because nobody answered.
    assert!(
        stdout.contains("Presenting concepts to the developer"),
        "the campaign must deliver through the feedback subsystem; stdout was:\n{stdout}"
    );
    assert!(
        stdout.contains("No concept selected"),
        "an unattended campaign must stop at the hand-off; stdout was:\n{stdout}"
    );
    assert!(
        !trace.contains("The developer reviewed the concepts and chose"),
        "finalization must not run for a concept nobody chose; prompts seen:\n{trace}"
    );

    t.assert_only_the_named_agent_spoke();
}

/// `ah design --loop agentic` hands the campaign to a Manager agent.
///
/// The same reasoning as the other agentic modes: there is no fixed loop to
/// script, so what is asserted is the hand-off — the per-target playbook, the
/// campaign conventions and the target's own skill file, rendered together and
/// delivered to an agent.
fn drive_design_agentic(agent: &str) {
    require_agent!(agent, Seam::Ask);
    let t = setup(agent, "design-logo.yaml");

    let (stdout, stderr, ok) = t.run_ah(&[
        "design",
        "--loop",
        "agentic",
        "--agent",
        agent,
        "--content-dir",
        "previews",
        "logo",
        "A mark for a task manager",
    ]);
    let trace = t.prompt_trace();
    assert!(ok, "{stdout}\n{stderr}\n--- prompts seen ---\n{trace}");

    assert!(
        stdout.replace('\\', "/").contains("loops/agentic/design.js"),
        "`ah design --loop agentic` must run its own loop script; stdout was:\n{stdout}"
    );
    // The playbook is the per-target Manager asset, not an improvised brief.
    assert!(
        trace.contains("You are orchestrating a logo design process"),
        "the campaign must hand the logo playbook to the Manager; prompts seen:\n{trace}"
    );
    // …assembled with the campaign conventions the loop owns, and with the
    // target's own skill file, which is what makes it a LOGO campaign rather
    // than a generic one.
    assert!(
        trace.contains("A mark for a task manager"),
        "the developer's brief must reach the Manager; prompts seen:\n{trace}"
    );
    assert!(
        trace.contains("Serve previews from `previews/`"),
        "the campaign conventions must reach the Manager; prompts seen:\n{trace}"
    );
    assert!(
        trace.contains("## Skill: Logo-Design"),
        "the target's skill file must reach the Manager; prompts seen:\n{trace}"
    );
    assert!(
        !trace.contains("{{PLAYBOOK}}") && !trace.contains("{{BRIEF}}"),
        "the campaign prompt reached the agent with placeholders unsubstituted:\n{trace}"
    );
    assert!(
        stdout.contains("Design campaign session spawned"),
        "the Manager must be spawned as a session; stdout was:\n{stdout}"
    );

    t.assert_only_the_named_agent_spoke();
}

/// The style directions the fan-out campaign explores, in the order the widths
/// take them: a 2-wide run gets the first two, a 3-wide run gets all three.
///
/// They are ordinary words rather than fixture ids, because the scenario does
/// not know them — it captures whichever direction the prompt carries.
const DESIGN_FANOUT_STYLES: [&str; 3] = ["Minimalist", "Brutalist", "Editorial"];

/// Every style direction that actually reached an exploring agent, read off
/// what the agents sent upstream.
///
/// A SET rather than a count, deliberately. The number of requests carrying a
/// prompt is the agent's own business — a CLI that re-sends its opening turn, or
/// probes the endpoint with it first, makes a count say three where one session
/// ran. What the fan-out width is a claim about is how many DISTINCT directions
/// were dispatched, and that is invariant to any of it.
fn explored_directions(t: &LoopModeTest) -> std::collections::BTreeSet<String> {
    const MARKER: &str = "Your assigned direction: ";
    let mut directions = std::collections::BTreeSet::new();
    for prompt in t.agent_prompts() {
        for (index, _) in prompt.match_indices(MARKER) {
            let rest = &prompt[index + MARKER.len()..];
            let direction = rest.split_whitespace().next().unwrap_or_default();
            if !direction.is_empty() {
                directions.insert(direction.to_string());
            }
        }
    }
    directions
}

/// One campaign at one width, driven by `design-fanout.yaml`.
///
/// Returns the set of directions the run actually explored, read off the
/// workspace and off what the agents sent upstream.
fn run_design_fanout(agent: &str, width: usize) -> std::collections::BTreeSet<String> {
    let styles = &DESIGN_FANOUT_STYLES[..width];
    let t = setup(agent, "design-fanout.yaml");

    let mut args: Vec<String> = vec![
        "design".into(),
        "--loop".into(),
        "rigid".into(),
        "--agent".into(),
        agent.into(),
    ];
    for style in styles {
        args.push("--styles".into());
        args.push((*style).into());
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

    let (stdout, stderr, ok) = t.run_ah(&borrowed);
    let trace = t.prompt_trace();
    assert!(
        ok,
        "width {width}: {stdout}\n{stderr}\n--- prompts seen ---\n{trace}"
    );

    // Every direction the DEVELOPER named was explored, and each concept's
    // artifacts carry that concept's own name — so one role definition really
    // did answer for each sibling rather than one answer being reused.
    for style in styles {
        let slug = style.to_lowercase();
        assert!(
            trace.contains(&format!("Your assigned direction: {style}")),
            "width {width}: the {style} direction was never explored; prompts seen:\n{trace}"
        );
        for artifact in ["logo.svg", "preview.html", "review.json", "refined.txt"] {
            assert!(
                t.exists(&format!("previews/{slug}/{artifact}")),
                "width {width}: previews/{slug}/{artifact} is missing; prompts seen:\n{trace}"
            );
        }
        assert!(
            t.read(&format!("previews/{slug}/preview.html")).contains(style),
            "width {width}: the {style} preview must be the {style} concept's own"
        );
        assert!(
            t.read(&format!("previews/{slug}/refined.txt")).contains(style),
            "width {width}: the {style} refinement must name the concept it refined"
        );
    }
    // …and no OTHER direction was: a scenario whose fan-out came from the
    // fixture would keep exploring the ones it had roles for.
    for style in DESIGN_FANOUT_STYLES.iter().skip(width) {
        assert!(
            !t.exists(&format!("previews/{}", style.to_lowercase())),
            "width {width}: {style} was explored although the run did not ask for it"
        );
        assert!(
            !trace.contains(&format!("Your assigned direction: {style}")),
            "width {width}: {style} reached an agent although the run did not ask for it"
        );
    }

    // Each concept walked its OWN score curve, off its own cursor: 6, then 9.
    // A shared cursor would hand the second concept the first one's exhausted
    // position and score it "already good" on its first look.
    let below_bar = stdout.matches("6/8").count();
    let cleared = stdout.matches("9/8").count();
    assert_eq!(
        below_bar, width,
        "width {width}: every concept must be scored below the bar once; stdout was:\n{stdout}"
    );
    assert_eq!(
        cleared, width,
        "width {width}: every concept must then clear the bar; stdout was:\n{stdout}"
    );

    // The refinement turn scripted what it COST, and the mocked provider put
    // exactly that on the wire. Read off the provider's own response log —
    // these numbers appear in no prompt, so nothing but the directive could
    // have produced them.
    //
    // `amp` is the exception, and it is an exception about the PROTOCOL rather
    // than a tolerance: amp runs its inference server-side and never sends an
    // LLM request, so there is no response for a `usage` block to ride on and
    // inventing one would be inventing wire format. That case is asserted
    // POSITIVELY — no usage at all, and every request really is amp's own
    // thread-actor protocol — so a dialect-speaking agent that stopped
    // reporting usage cannot land here quietly.
    let usage = t.upstream_usage_pairs();
    if usage.is_empty() {
        let requests = t.upstream_requests();
        let wires: Vec<Option<&str>> = requests.iter().map(|r| r.wire.as_deref()).collect();
        assert_eq!(
            agent, "amp",
            "width {width}: `{agent}` reported no token usage at all. Only an agent that sends no \
             LLM request may do that, and `{agent}` is not one; wires seen: {wires:?}"
        );
        assert!(
            wires.iter().all(|wire| *wire == Some("amp")),
            "width {width}: `amp` reported no token usage, but it did send LLM traffic, so the \
             usage directive should have reached it; wires seen: {wires:?}"
        );
    } else {
        assert!(
            usage.contains(&(41000, 850)),
            "width {width}: the scripted per-turn usage never reached the wire; the provider \
             reported {usage:?}"
        );
    }

    // The fan-out the run PRODUCED, read two independent ways: the concept
    // directories on disk, and the directions that reached an agent.
    let concept_dirs = std::fs::read_dir(t.workspace().join("previews"))
        .expect("the campaign writes its concepts under previews/")
        .filter_map(Result::ok)
        .filter(|entry| entry.path().is_dir())
        .count();
    assert_eq!(
        concept_dirs, width,
        "width {width}: the campaign produced {concept_dirs} concept directories. The scenario \
         file names no width at all, so this is the width the developer asked for or it is a bug"
    );

    t.assert_only_the_named_agent_spoke();

    explored_directions(&t)
}

/// ONE role definition per phase, fanned out to as many concepts as the INPUT
/// names — asserted by running the SAME scenario at two widths.
///
/// The point of the pair is what a single width cannot show. A fixture with a
/// role per style passes a 2-wide assertion whether or not the loop read the
/// `--styles` flag at all, because the fixture and the input happen to agree.
/// Running the same unedited file at 2 and at 3 separates them: the width has
/// to come from the command line, because the file does not contain it.
///
/// This is also the case that exercises interleaved fan-out end to end — the
/// exploration sessions run concurrently, so their requests reach the mocked
/// provider in no fixed order, and every one of them is placed by what its own
/// prompt says.
fn drive_design_fanout(agent: &str) {
    require_agent!(agent, Seam::SessionEdit);
    let expected = |width: usize| -> std::collections::BTreeSet<String> {
        DESIGN_FANOUT_STYLES[..width].iter().map(|style| (*style).to_string()).collect()
    };
    let narrow = run_design_fanout(agent, 2);
    let wide = run_design_fanout(agent, 3);
    assert_eq!(
        narrow,
        expected(2),
        "a 2-wide run must explore exactly the two directions it named"
    );
    assert_eq!(
        wide,
        expected(3),
        "a 3-wide run must explore exactly the three directions it named"
    );
    assert!(
        wide.len() > narrow.len(),
        "the same scenario file must produce a wider fan-out for a wider input, or the width came \
         from the fixture rather than from the developer"
    );
}

// ---------------------------------------------------------------------------
// ask with a declared output shape (M15)
// ---------------------------------------------------------------------------

/// A workflow that puts three schema'd asks to the real fan-out and records what
/// came back.
///
/// It talks to the SDK over plain HTTP rather than importing `@agent-harbor/sdk`
/// because it is written into the run's temp workspace, where nothing resolves a
/// workspace package. What is under test is the SERVER's behaviour, and the wire
/// shape is the same either way.
///
/// The marker in each prompt is what routes the request to its scenario role —
/// content, never arrival order. A repair re-ask lands between the three asks,
/// so an ordinal fixture would answer the wrong one.
const ASK_SCHEMA_DRIVER: &str = r#"import * as fs from 'node:fs';

const base = process.env.AH_SDK_BASE_URL;
const token = process.env.AH_SDK_TOKEN;
const agent = process.argv[2];
if (!base || !token) {
  throw new Error(`the workflow was not handed SDK credentials: base=${base} token=${!!token}`);
}

const schema = {
  type: 'object',
  required: ['category', 'confidence'],
  properties: {
    category: { enum: ['flake', 'regression', 'infra'] },
    confidence: { type: 'number', minimum: 0, maximum: 1 },
  },
};

async function ask(marker) {
  const response = await fetch(`${base}/ask`, {
    method: 'POST',
    headers: { Authorization: `AhSdkToken ${token}`, 'Content-Type': 'application/json' },
    body: JSON.stringify({
      prompt: `Classify this failure. Case marker: ${marker}`,
      onlyAgents: true,
      include: [agent],
      incognito: true,
      modality: 'instant',
      schema,
    }),
  });
  const text = await response.text();
  let body;
  try {
    body = JSON.parse(text);
  } catch {
    body = { unparseable: text };
  }
  return { status: response.status, body };
}

const out = {
  ok: await ask('ASK-SCHEMA-CASE-OK'),
  repair: await ask('ASK-SCHEMA-CASE-REPAIR'),
  never: await ask('ASK-SCHEMA-CASE-NEVER'),
};
fs.writeFileSync('ask-schema-result.json', JSON.stringify(out, null, 2));
console.log('ASK SCHEMA DRIVER DONE');
"#;

/// `ask` with a declared schema, end to end, with only the PROVIDER mocked.
///
/// The three outcomes the milestone names, in one run against the real agent CLI
/// and the real `llm-api-proxy` MITM seam:
///
/// - in shape on the first turn         -> a validated `value`, no error;
/// - out of shape, then repaired        -> a validated `value`, no error, and
///   the repair carried the validator's own words back to the provider;
/// - never in shape                     -> a RESULT carrying `error`, and a
///   `200` — not a thrown call, because a fan-out where the other providers
///   answered is still a success.
///
/// The last case is the one worth stating twice: a schema that made an
/// unsatisfiable answer throw would take a four-way fan-out down over one
/// provider, and the caller would lose three answers it had already paid for.
///
/// Not expanded over the agent matrix: the property is the SERVER's, and the
/// per-agent seam is covered by the modes above. It still names its agent and
/// still asserts that only that agent spoke.
#[test]
fn ask_with_a_declared_schema_validates_repairs_and_reports_the_provider_that_cannot() {
    require_agent!("claude", Seam::Ask);
    let t = setup("claude", "ask-schema.yaml");
    std::fs::write(
        t.workspace().join("ask-schema-driver.mjs"),
        ASK_SCHEMA_DRIVER,
    )
    .expect("write the ask driver");

    t.run_ah_ok(&["exec", "ask-schema-driver.mjs", "claude"]);

    let recorded: serde_json::Value =
        serde_json::from_str(&t.read("ask-schema-result.json")).expect("driver wrote JSON");

    let case = |name: &str| -> &serde_json::Value { &recorded[name] };
    let sole_result = |name: &str| -> &serde_json::Value {
        let results = case(name)["body"]["results"]
            .as_array()
            .unwrap_or_else(|| panic!("no results for {name}: {}", case(name)));
        assert_eq!(
            results.len(),
            1,
            "the driver asked one provider for {name}: {}",
            case(name)
        );
        &results[0]
    };

    // Every ask is a 200: none of the three is an endpoint failure.
    for name in ["ok", "repair", "never"] {
        assert_eq!(
            case(name)["status"].as_u64(),
            Some(200),
            "{name} must be answered, not refused: {}",
            case(name)
        );
    }

    let ok = sole_result("ok");
    assert!(
        ok["error"].is_null(),
        "in-shape answer carried an error: {ok}"
    );
    assert_eq!(ok["value"]["category"].as_str(), Some("flake"), "{ok}");

    let repaired = sole_result("repair");
    assert!(
        repaired["error"].is_null(),
        "a provider that repaired its answer is not an error: {repaired}"
    );
    assert_eq!(
        repaired["value"]["category"].as_str(),
        Some("regression"),
        "the REPAIRED answer is the one returned: {repaired}"
    );

    let never = sole_result("never");
    assert!(
        never["error"].as_str().is_some_and(|error| !error.is_empty()),
        "a provider that could not satisfy the schema must carry `error`: {never}"
    );
    assert!(never["value"].is_null(), "and no value: {never}");

    // The repair fed the validator's own words back to the PROVIDER — asserted
    // on what the agent actually sent upstream, not on the scenario's text.
    let upstream = t.prompt_trace();
    assert!(
        upstream.contains("did not satisfy the required"),
        "no repair re-ask reached the provider:\n{upstream}"
    );
    assert!(
        upstream.contains("/category") && upstream.contains("/confidence"),
        "the repair must name the failing paths:\n{upstream}"
    );

    t.assert_only_the_named_agent_spoke();
}

// The generated loop-mode × agent matrix.
include!(concat!(env!("OUT_DIR"), "/loop_mode_matrix.rs"));
