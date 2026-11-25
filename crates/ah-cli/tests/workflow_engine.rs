// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end coverage for the Generalized Workflow Engine surface:
//! `ah exec`, `ah design`, and the compiled workflow routers under
//! `ah-lib/dist/workflows/`.
//!
//! A full run drives real agent sessions against a REST daemon and is not
//! reproducible hermetically. What IS reproducible — and what every regression
//! in this area has actually been — is the contract between the Rust engine and
//! the TypeScript routers:
//!
//!   1. Each router picks the right loop script for its flags.
//!   2. A multi-word goal survives as ONE argument through the directive line.
//!   3. Flags the CLI forwards are flags the router accepts (an unknown option
//!      is a hard commander error, not a warning).
//!   4. Prompts come from `ah-lib/workflows/`, and an ah-lib overlay overrides
//!      them — the property that makes prompts operator-tunable at all.
//!
//! These run `node` against the compiled `ah-lib/dist`, which `just test-rust`
//! guarantees via its `build-loop-driver` prerequisite. When that build has not
//! been run (a bare `cargo nextest`), the tests record a skip rather than
//! failing on a missing artifact.

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "common/user_profile.rs"]
mod user_profile;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn ah_lib_dir() -> PathBuf {
    repo_root().join("ah-lib")
}

fn workflow_script(name: &str) -> PathBuf {
    ah_lib_dir().join("dist").join("workflows").join(format!("{name}.js"))
}

fn loop_script(relative: &str) -> PathBuf {
    ah_lib_dir().join("dist").join("loops").join(relative)
}

/// Whether the compiled workflow scripts and a node interpreter are available.
/// Records a CI skip and returns false when they are not.
fn workflows_available(test_name: &str) -> bool {
    if !workflow_script("spec").exists() {
        ci_skip_tracker::record_skipped_test(
            test_name,
            "ah-lib/dist not built — run `just build-loop-driver`",
        );
        return false;
    }
    if Command::new("node").arg("--version").reliable_output().is_err() {
        ci_skip_tracker::record_skipped_test(test_name, "no node interpreter on PATH");
        return false;
    }
    true
}

/// Run a compiled script with `node` and return `(stdout, stderr, success)`.
fn run_node(script: &Path, args: &[&str], env: &[(&str, &Path)]) -> (String, String, bool) {
    let mut cmd = Command::new("node");
    cmd.arg(script).args(args).current_dir(repo_root());
    for (key, value) in env {
        cmd.env(key, value);
    }
    let out = cmd.reliable_output().expect("run node");
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.success(),
    )
}

fn run_workflow(name: &str, args: &[&str]) -> (String, String, bool) {
    run_node(&workflow_script(name), args, &[])
}

/// The single `@run-script` directive a router emitted.
fn directive(stdout: &str) -> String {
    let lines: Vec<&str> = stdout.lines().filter(|l| l.starts_with("@run-script ")).collect();
    assert_eq!(
        lines.len(),
        1,
        "expected exactly one @run-script directive, got:\n{stdout}"
    );
    lines[0].trim_start_matches("@run-script ").to_string()
}

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

// ---------------------------------------------------------------------------
// Router dispatch
// ---------------------------------------------------------------------------

#[test]
fn spec_router_dispatches_every_documented_action() {
    if !workflows_available("spec_router_dispatches_every_documented_action") {
        return;
    }

    // `Spec-Writing.md` §Subcommands: new (rigid), refine (agentic default),
    // consolidate (smart), status.
    for (args, expected) in [
        (vec!["new", "goal"], "loops/rigid/spec-new.js"),
        (vec!["refine"], "loops/agentic/spec-refine.js"),
        (vec!["refine", "--loop=rigid"], "loops/rigid/spec-refine.js"),
        (vec!["refine", "--loop=smart"], "loops/smart/spec-refine.js"),
        (vec!["consolidate"], "loops/smart/spec-consolidate.js"),
        (vec!["status"], "loops/subcommands/spec-status.js"),
    ] {
        let (stdout, stderr, ok) = run_workflow("spec", &args);
        assert!(ok, "`spec {args:?}` failed: {stderr}");
        assert!(
            directive(&stdout).starts_with(&format!("ah-lib/dist/{expected}")),
            "`spec {args:?}` routed to the wrong loop:\n{stdout}"
        );
    }
}

/// `/spec bootstrap-index` routes to the loop that runs the native generator,
/// forwards only `--workspace` and `--output` (no campaign flags, no domain),
/// and that loop, run with `AH_BIN` naming the compiled `ah`, writes the
/// Workspace Index and standing state the native command writes
/// (`specs/Spec-Index-Agent.md` § "ah spec bootstrap-index").
#[test]
fn spec_router_runs_the_native_bootstrap_index() {
    if !workflows_available("spec_router_runs_the_native_bootstrap_index") {
        return;
    }
    let (stdout, stderr, ok) = run_workflow(
        "spec",
        &[
            "bootstrap-index",
            "--workspace=some ws",
            "--output=out/index.md",
        ],
    );
    assert!(ok, "`spec bootstrap-index` failed: {stderr}");
    let line = directive(&stdout);
    assert_eq!(
        line,
        "ah-lib/dist/loops/subcommands/spec-bootstrap-index.js \"--workspace=some ws\" --output=out/index.md",
        "{stdout}"
    );

    let workspace = tempfile::tempdir().expect("workspace");
    let home = tempfile::tempdir().expect("home");
    std::fs::create_dir(workspace.path().join(".git")).expect("mark the repository");
    std::fs::create_dir(workspace.path().join("specs")).expect("specs dir");
    std::fs::write(workspace.path().join("specs/One.md"), "# One\n\nFirst.\n").expect("spec");
    let workspace_flag = format!("--workspace={}", workspace.path().display());
    let (stdout, stderr, ok) = run_node(
        &loop_script("subcommands/spec-bootstrap-index.js"),
        &[&workspace_flag],
        &[
            ("AH_BIN", &ah_bin()),
            ("AH_HOME", home.path()),
            ("HOME", home.path()),
            ("XDG_CONFIG_HOME", &home.path().join("xdg")),
            ("AH_LOG_FILE", &home.path().join("ah.log")),
        ],
    );
    assert!(ok, "the bootstrap-index loop failed: {stdout}{stderr}");
    assert!(stdout.contains("Workspace Index created: "), "{stdout}");
    let index = std::fs::read_to_string(workspace.path().join(".ah/workspace-index.md"))
        .expect("the loop wrote the index");
    assert!(
        index.contains("- [`specs/One.md`](../specs/One.md) — **One** — First.\n"),
        "{index}"
    );
    assert!(workspace.path().join(".ah/manager-journal/standing-state.org").is_file());
}

/// M26: all three refinement domains reach ONE engine.
///
/// The assertion is deliberately that the scripts are the SAME strings the spec
/// router emits, not merely that each router names a plausible script. Three
/// routers pointing at three copies of a refinement loop would satisfy "research
/// refine works" and would be the exact defect this milestone exists to avoid —
/// so the table below is built from the spec domain's answers and the other two
/// are required to match it.
///
/// It fails before the port, and not subtly: `research.ts` and `plan.ts` had no
/// `refine` action at all, so `refine` was read as the project description and
/// both routed to their generation pipeline.
#[test]
fn every_refinement_domain_reaches_the_same_engine() {
    if !workflows_available("every_refinement_domain_reaches_the_same_engine") {
        return;
    }

    for action in [
        vec!["refine"],
        vec!["refine", "--loop=rigid"],
        vec!["refine", "--loop=smart"],
        vec!["refine", "--review-only"],
        vec!["refine", "--apply-findings=f.org"],
        vec!["consolidate"],
        vec!["status"],
    ] {
        let (stdout, stderr, ok) = run_workflow("spec", &action);
        assert!(ok, "`spec {action:?}` failed: {stderr}");
        let spec_line = directive(&stdout);
        let spec_script = spec_line.split_whitespace().next().unwrap().to_string();
        assert!(
            spec_line.contains("--domain=spec"),
            "the spec router must name its own domain: {spec_line}"
        );

        for domain in ["research", "plan"] {
            let (stdout, stderr, ok) = run_workflow(domain, &action);
            assert!(ok, "`{domain} {action:?}` failed: {stderr}");
            let line = directive(&stdout);
            assert_eq!(
                line.split_whitespace().next().unwrap(),
                spec_script,
                "`{domain} {action:?}` must run the SAME loop script as spec, not a copy: {line}"
            );
            assert!(
                line.contains(&format!("--domain={domain}")),
                "`{domain} {action:?}` must name its domain: {line}"
            );
            assert!(
                !line.contains("--domain=spec"),
                "`{domain} {action:?}` must not claim the spec domain: {line}"
            );
        }
    }

    // The generation pipelines are untouched: a bare description is still a
    // description, not an action nobody declared.
    for (workflow, expected) in [
        ("research", "loops/rigid/research.js"),
        ("plan", "loops/rigid/plan.js"),
    ] {
        let (stdout, stderr, ok) = run_workflow(workflow, &["a project description"]);
        assert!(ok, "bare `{workflow}` failed: {stderr}");
        let line = directive(&stdout);
        assert!(
            line.contains(expected),
            "bare `{workflow}` must still run its generation pipeline: {line}"
        );
        assert!(
            line.contains(r#""a project description""#),
            "the description must survive as one token: {line}"
        );
    }
}

/// M26: no domain falls through to a default.
///
/// The engine is shared and only `--domain` tells the three campaigns apart, so
/// a loop that guessed would refine one artifact while recording into another
/// domain's ledger — and every visible signal would say the campaign was
/// healthy. Both the MISSING and the MISSPELLED case are refusals, because a
/// typo that silently became `spec` is the same failure with a different cause.
///
/// This fails before the fix: every loop script but `spec-status.js` hard-coded
/// `'spec'`, and `spec-status.js` defaulted to it.
#[test]
fn no_refinement_loop_defaults_its_domain() {
    if !workflows_available("no_refinement_loop_defaults_its_domain") {
        return;
    }

    for script in [
        "rigid/spec-refine.js",
        "smart/spec-refine.js",
        "agentic/spec-refine.js",
        "smart/spec-consolidate.js",
        "subcommands/spec-review-only.js",
        "subcommands/spec-status.js",
    ] {
        for args in [
            vec!["--project-name=demo", "--agent=claude", "--dry-run"],
            vec![
                "--project-name=demo",
                "--agent=claude",
                "--dry-run",
                "--domain=spce",
            ],
        ] {
            let (stdout, stderr, ok) = run_node(
                &loop_script(script),
                &args,
                &[("AH_LIB_DIR", &ah_lib_dir())],
            );
            assert!(
                !ok,
                "{script} proceeded without a declared domain ({args:?}):\n{stdout}"
            );
            assert!(
                stderr.contains("--domain=spec|research|plan"),
                "{script} must name the flag and its valid values ({args:?}): {stderr}"
            );
        }
    }
}

#[test]
fn spec_refine_subtools_take_precedence_over_the_loop_mode() {
    if !workflows_available("spec_refine_subtools_take_precedence_over_the_loop_mode") {
        return;
    }

    // The agentic supervisor drives review and apply as separate rigid tools;
    // asking for either must not start a whole campaign.
    let (stdout, _, ok) = run_workflow(
        "spec",
        &["refine", "--review-only", "--bundles=agentharborfs"],
    );
    assert!(ok);
    assert!(directive(&stdout).contains("loops/subcommands/spec-review-only.js"));

    let (stdout, _, ok) = run_workflow("spec", &["refine", "--apply-findings=f.org"]);
    assert!(ok);
    assert!(directive(&stdout).contains("loops/subcommands/spec-apply-findings.js"));
}

#[test]
fn implement_router_dispatches_on_the_outer_loop_mode() {
    if !workflows_available("implement_router_dispatches_on_the_outer_loop_mode") {
        return;
    }

    // Axis A from `Adaptive-Execution-Loops.milestones.org` line 18-22. All FOUR
    // modes are implemented: `smart` and `program` used to refuse here, which is
    // what M10 of `ah-workflow-commands.milestones.org` closed.
    //
    // Each mode's script is asserted to EXIST, not merely to be named. A router
    // that points at a script nobody compiled is the same defect as one that
    // refuses — the run dies either way — and this is the assertion that keeps
    // "implemented" from meaning "mentioned".
    for (mode, expected) in [
        ("rigid", "loops/rigid/implement.js"),
        ("smart", "loops/smart/implement.js"),
        ("agentic", "loops/agentic/implement.js"),
        ("program", "loops/program/implement.js"),
    ] {
        let (stdout, stderr, ok) = run_workflow("implement", &[&format!("--loop={mode}")]);
        assert!(ok, "`implement --loop={mode}` failed: {stderr}");
        let line = directive(&stdout);
        assert!(
            line.contains(expected),
            "`--loop={mode}` routed to the wrong loop: {line}"
        );
        assert!(
            loop_script(expected.trim_start_matches("loops/")).exists(),
            "{mode} names a script that does not exist: {expected}"
        );
    }

    // rigid is the documented default.
    let (stdout, _, ok) = run_workflow("implement", &[]);
    assert!(ok);
    assert!(directive(&stdout).contains("loops/rigid/implement.js"));

    let (_, stderr, ok) = run_workflow("implement", &["--loop=nonsense"]);
    assert!(!ok);
    assert!(stderr.contains("Unknown loop mode"), "got: {stderr}");
}

#[test]
fn design_router_defaults_to_the_manager_driven_campaign() {
    if !workflows_available("design_router_defaults_to_the_manager_driven_campaign") {
        return;
    }

    // The playbooks are explicit that the rigid loop is the weaker option, so
    // the default must be agentic.
    let (stdout, _, ok) = run_workflow("design", &["logo", "a mark"]);
    assert!(ok);
    assert!(directive(&stdout).contains("loops/agentic/design.js"));

    let (stdout, _, ok) = run_workflow("design", &["logo", "--loop=rigid", "a mark"]);
    assert!(ok);
    assert!(directive(&stdout).contains("loops/rigid/design.js"));

    let (_, stderr, ok) = run_workflow("design", &[]);
    assert!(!ok, "a design with no target must not proceed");
    assert!(stderr.contains("No design target"), "got: {stderr}");
}

// ---------------------------------------------------------------------------
// The directive contract
// ---------------------------------------------------------------------------

#[test]
fn a_multi_word_goal_survives_as_one_argument() {
    if !workflows_available("a_multi_word_goal_survives_as_one_argument") {
        return;
    }

    // Whitespace-splitting the directive line turned every goal into several
    // arguments with stray quotes attached. The router must quote it and the
    // engine must put it back together as one token.
    let (stdout, _, ok) = run_workflow("spec", &["new", "Build a task app"]);
    assert!(ok);
    let line = directive(&stdout);
    assert!(
        line.contains(r#""Build a task app""#),
        "the goal must be emitted as one quoted token, got: {line}"
    );

    // An embedded quote must round-trip rather than terminate the argument.
    let (stdout, _, ok) = run_workflow("spec", &["new", r#"a "quoted" goal"#]);
    assert!(ok);
    assert!(
        directive(&stdout).contains(r#""a \"quoted\" goal""#),
        "embedded quotes must be escaped: {stdout}"
    );
}

#[test]
fn every_flag_the_cli_forwards_is_a_flag_the_router_accepts() {
    if !workflows_available("every_flag_the_cli_forwards_is_a_flag_the_router_accepts") {
        return;
    }

    // Commander rejects an unknown option outright, so a flag the Rust side
    // forwards but the router never declared is a hard failure at run time.
    // These are the exact sets `ImplementArgs`/`PlanNewArgs`/`ResearchArgs`
    // build.
    let (stdout, stderr, ok) = run_workflow(
        "implement",
        &[
            "--file=plan.milestones.org",
            "--milestones=M1-M3",
            "--guidance=focus on the parser",
            "--agent=codex",
            "--model=opus",
            "--working-copy=in-place",
            "--milestone-strategy=auto",
            "--pin-agent",
            "--no-sandbox",
            "--non-interactive",
            "--mode=opaque",
            "--max-retries=3",
            "--timeout=7200000",
            "--auto-answer=all",
        ],
    );
    assert!(ok, "implement rejected a forwarded flag: {stderr}");
    let line = directive(&stdout);
    for expected in [
        "--file=plan.milestones.org",
        "--milestones=M1-M3",
        "--model=opus",
        "--pin-agent",
        "--no-sandbox",
        "--non-interactive",
    ] {
        assert!(
            line.contains(expected),
            "implement dropped {expected}: {line}"
        );
    }

    let (stdout, stderr, ok) = run_workflow(
        "plan",
        &[
            "--from-spec=specs/p",
            "--from-features=specs/f",
            "--output=p.org",
            "--milestones=8",
            "--parallel-tracks",
            "--tracks=backend",
            "--tracks=frontend",
            "--review",
            "--iterations=auto",
            "--no-final-review",
            "--dry-run",
            "--related-spec=a.md",
            "--related-spec=b.md",
            "--directory=specs/Public",
            "--force",
            "--skip-gate",
            "--no-stream",
            "a goal",
        ],
    );
    assert!(ok, "plan rejected a forwarded flag: {stderr}");
    let line = directive(&stdout);
    // Repeatable flags must keep every value, not just the last.
    assert!(line.contains("--tracks=backend") && line.contains("--tracks=frontend"));
    assert!(line.contains("--related-spec=a.md") && line.contains("--related-spec=b.md"));
    // Negated flags collapse onto one commander key and used to vanish.
    assert!(
        line.contains("--no-final-review"),
        "dropped --no-final-review: {line}"
    );
    assert!(line.contains("--no-stream"), "dropped --no-stream: {line}");
    assert!(line.contains("--skip-gate"), "dropped --skip-gate: {line}");

    let (stdout, stderr, ok) = run_workflow(
        "research",
        &[
            "--output-dir=specs/f",
            "--project-name=demo",
            "--include=chatgpt",
            "--include=gemini",
            "--iterations=3",
            "--no-auto-halt",
            "--no-stream",
            "--json",
            "--verbose",
            "a description",
        ],
    );
    assert!(ok, "research rejected a forwarded flag: {stderr}");
    let line = directive(&stdout);
    assert!(line.contains("--include=chatgpt") && line.contains("--include=gemini"));
    assert!(
        line.contains("--no-auto-halt"),
        "dropped --no-auto-halt: {line}"
    );
    assert!(line.contains("--no-stream"), "dropped --no-stream: {line}");
}

/// `--graph` (forwarded by `ImplementArgs` when set) selects the graph-backed
/// adapter of a fixed loop — the mode's shipped graph — keeps the mode, and is
/// refused for a mode that has no shipped graph before any script runs.
#[test]
fn graph_selects_the_shipped_graph_adapter_of_a_fixed_loop_only() {
    if !workflows_available("graph_selects_the_shipped_graph_adapter_of_a_fixed_loop_only") {
        return;
    }
    for mode in ["rigid", "smart"] {
        let loop_flag = format!("--loop={mode}");
        let (stdout, stderr, ok) = run_workflow(
            "implement",
            &[
                "--file=plan.milestones.org",
                &loop_flag,
                "--agent=codex",
                "--graph",
            ],
        );
        assert!(ok, "implement --graph --loop {mode} was refused: {stderr}");
        let line = directive(&stdout);
        assert!(
            line.contains("loops/graph/implement.js") && line.contains(&loop_flag),
            "--graph --loop {mode} must run the graph adapter for {mode}: {line}"
        );
        // Without `--graph`, the retained script adapter.
        let (stdout, _, ok) = run_workflow(
            "implement",
            &["--file=plan.milestones.org", &loop_flag, "--agent=codex"],
        );
        assert!(ok);
        assert!(
            directive(&stdout).contains(&format!("loops/{mode}/implement.js")),
            "{stdout}"
        );
    }
    for mode in ["agentic", "program"] {
        let loop_flag = format!("--loop={mode}");
        let (stdout, stderr, ok) = run_workflow(
            "implement",
            &[
                "--file=plan.milestones.org",
                &loop_flag,
                "--agent=codex",
                "--graph",
            ],
        );
        assert!(!ok, "--graph --loop {mode} must be refused: {stdout}");
        assert!(
            stderr.contains("has none") && !stdout.contains("@run-script"),
            "--graph --loop {mode}: {stdout}{stderr}"
        );
    }
}

/// The plan `ah implement` reads in
/// [`graph_is_refused_by_ah_implement_on_the_native_driver`]: one pending
/// milestone, which is all either driver needs to have a campaign to run.
const NATIVE_DRIVER_PLAN: &str = r#"#+TITLE: Native Driver Probe

* Milestones

** M0: Bootstrap
   :PROPERTIES:
   :status: planned
   :depends_on:
   :END:

*** Deliverables
    - [ ] Initialize repository
"#;

/// `ah implement --graph` on an invocation the native loop driver keeps
/// (`--mode transparent`, or the curated-backlog `--milestone-strategy`) is
/// refused by the real binary — never run on the native driver with `--graph`
/// silently dropped, since that driver has no shipped graph
/// (`specs/CLI/ai-workflow.md` `--graph`).
///
/// `--dry-run` keeps both sides hermetic: without the refusal the native
/// driver would print its plan and succeed, so the control below (the same
/// invocation without `--graph` does exactly that) is what makes a missing
/// refusal visible here as a success instead of an agent launch.
#[test]
fn graph_is_refused_by_ah_implement_on_the_native_driver() {
    let dir = tempfile::tempdir().expect("tempdir");
    let plan = dir.path().join("plan.milestones.org");
    std::fs::write(&plan, NATIVE_DRIVER_PLAN).expect("write plan");
    let plan_arg = format!("--file={}", plan.display());
    let implement = |extra: &[&str]| {
        let profile = dir.path().join("profile");
        let out = Command::new(ah_bin())
            .envs(user_profile::user_profile_env(&profile))
            .args(["implement", &plan_arg, "--loop=rigid", "--agent=codex", "--dry-run"])
            .args(extra)
            .current_dir(dir.path())
            .reliable_output()
            .expect("run ah implement");
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    for native in [
        &["--mode=transparent"][..],
        &["--milestone-strategy=backlog"][..],
    ] {
        let (ok, stdout, stderr) = implement(native);
        assert!(
            ok && stdout.contains("M0"),
            "control: {native:?} without --graph is a native-driver dry run: {stdout}{stderr}"
        );
        let (ok, stdout, stderr) = implement(&[native, &["--graph"][..]].concat());
        assert!(!ok, "{native:?} --graph must be refused: {stdout}");
        assert!(
            stderr.contains("native loop driver") && !stdout.contains("M0"),
            "{native:?} --graph must be refused before the driver runs: {stdout}{stderr}"
        );
    }
}

// ---------------------------------------------------------------------------
// Prompts live in ah-lib
// ---------------------------------------------------------------------------

#[test]
fn design_prompts_are_rendered_from_ah_lib_templates() {
    if !workflows_available("design_prompts_are_rendered_from_ah_lib_templates") {
        return;
    }

    let (stdout, stderr, ok) = run_node(
        &loop_script("rigid/design.js"),
        &[
            "--target=logo",
            "--prompt=a mark",
            "--styles=Minimalist",
            "--dry-run",
        ],
        &[("AH_LIB_DIR", &ah_lib_dir())],
    );
    assert!(ok, "design dry-run failed: {stderr}");

    // Text from `workflows/design/explore.md` and from the per-target fragment
    // `workflows/design/targets/logo/guardrails.md` must both be present — the
    // shared structure and the target-specific content are separate files.
    assert!(
        stdout.contains("@dry-run-prompt"),
        "no prompt block: {stdout}"
    );
    assert!(
        stdout.contains("Your assigned direction: Minimalist"),
        "explore.md was not rendered: {stdout}"
    );
    assert!(
        stdout.contains("legible at 16px"),
        "the logo guardrails fragment was not included: {stdout}"
    );
    // No template variable may reach an agent unsubstituted.
    assert!(
        !stdout.contains("{{"),
        "unsubstituted placeholder in: {stdout}"
    );
}

#[test]
fn an_ah_lib_overlay_overrides_a_workflow_prompt() {
    if !workflows_available("an_ah_lib_overlay_overrides_a_workflow_prompt") {
        return;
    }

    // The whole reason prompts live in ah-lib: `--ah-lib-overlay` must reach
    // the loop scripts, not just the in-process consumers.
    let tmp = tempfile::tempdir().expect("tempdir");
    let fragment_dir = tmp.path().join("workflows/design/targets/logo");
    std::fs::create_dir_all(&fragment_dir).expect("mkdir");
    std::fs::write(
        fragment_dir.join("guardrails.md"),
        "- OVERLAID GUARDRAIL: the mark must work as a 1-bit stencil.\n",
    )
    .expect("write overlay fragment");

    let (stdout, stderr, ok) = run_node(
        &loop_script("rigid/design.js"),
        &[
            "--target=logo",
            "--prompt=a mark",
            "--styles=Minimalist",
            "--dry-run",
        ],
        &[
            ("AH_LIB_DIR", &ah_lib_dir()),
            ("AH_LIB_OVERLAY_DIR", tmp.path()),
        ],
    );
    assert!(ok, "overlaid design dry-run failed: {stderr}");
    assert!(
        stdout.contains("OVERLAID GUARDRAIL"),
        "the overlay fragment was ignored: {stdout}"
    );
    assert!(
        !stdout.contains("legible at 16px"),
        "the overlay must replace the built-in fragment, not append to it: {stdout}"
    );
    // Files absent from the overlay still resolve against the base tree.
    assert!(
        stdout.contains("Your assigned direction: Minimalist"),
        "explore.md should still come from the base ah-lib: {stdout}"
    );
}

#[test]
fn the_agentic_refinement_driver_substitutes_every_campaign_variable() {
    if !workflows_available("the_agentic_refinement_driver_substitutes_every_campaign_variable") {
        return;
    }

    // One supervising-agent campaign per domain, each with its OWN playbook and
    // its OWN durable ledger. Unlike the fixed loops — which share a round body
    // and differ only in a framing fragment — the supervisor IS its playbook, so
    // a domain that inherited the spec one would run a spec campaign under a
    // research name. The ledger directory is asserted alongside it because the
    // two are the pair a mis-routed campaign gets wrong together.
    for (domain, ledger_dir, playbook_marker) in [
        ("spec", ".spec-refinement", "spec"),
        ("research", ".feature-discovery", "feature"),
        ("plan", ".plan-refinement", "plan"),
    ] {
        let (stdout, stderr, ok) = run_node(
            &loop_script("agentic/spec-refine.js"),
            &[
                "--project-name=myproj",
                "--output-dir=specs/myproj",
                // The agentic driver refuses to pick an agent for you (M22): a
                // hand-off that defaulted would run a whole campaign as an agent
                // nobody named. This test asserted variable substitution, not the
                // agent contract, so it names one.
                "--agent=claude",
                &format!("--domain={domain}"),
                "--dry-run",
            ],
            &[("AH_LIB_DIR", &ah_lib_dir())],
        );
        assert!(ok, "agentic {domain} refine dry-run failed: {stderr}");

        // The driver prompt is the canonical ah-lib playbook, pointed at this
        // campaign's ledger.
        assert!(stdout.contains("@dry-run-prompt"));
        assert!(stdout.contains("myproj"), "campaign name missing: {stdout}");
        assert!(
            stdout.contains(ledger_dir),
            "the {domain} ledger path must be the domain-specific one: {stdout}"
        );
        let playbook = stdout
            .lines()
            .find(|line| line.starts_with("Playbook: "))
            .unwrap_or_else(|| panic!("the dry run must name the playbook it rendered:\n{stdout}"));
        assert!(
            playbook.contains(playbook_marker),
            "{domain} rendered the wrong playbook: {playbook}"
        );
        // The playbooks use the `${var}` spelling; none may leak.
        assert!(
            !stdout.contains("${"),
            "unsubstituted driver variable in: {stdout}"
        );
    }
}

#[test]
fn a_design_target_without_a_playbook_is_refused() {
    if !workflows_available("a_design_target_without_a_playbook_is_refused") {
        return;
    }

    // The Manager playbook is the spec for what a design campaign IS, so a
    // target without one must fail rather than improvise.
    let (_, stderr, ok) = run_node(
        &loop_script("rigid/design.js"),
        &["--target=poster", "--dry-run"],
        &[("AH_LIB_DIR", &ah_lib_dir())],
    );
    assert!(!ok, "an unknown design target must not proceed");
    assert!(
        stderr.contains("agents/manager/design/poster.md"),
        "the error should name the missing playbook: {stderr}"
    );
}

// ---------------------------------------------------------------------------
// CLI surface
// ---------------------------------------------------------------------------

#[test]
fn design_help_documents_the_campaign_knobs() {
    let out = Command::new(ah_bin())
        .args(["design", "--help"])
        .reliable_output()
        .expect("run ah design --help");
    assert!(out.status.success());
    let help = String::from_utf8_lossy(&out.stdout);
    for flag in [
        "--loop",
        "--agent",
        "--manager",
        "--styles",
        "--concepts",
        "--max-rounds",
        "--score-threshold",
        "--content-dir",
        "--dry-run",
    ] {
        assert!(
            help.contains(flag),
            "ah design --help omits {flag}:\n{help}"
        );
    }
}

#[test]
fn exec_names_the_build_step_when_a_workflow_is_missing() {
    // A missing `ah-lib/dist` is the most common `ah exec` failure; the error
    // must say how to fix it instead of reporting a bare spawn failure.
    let profile = tempfile::tempdir().expect("tempdir");
    let out = Command::new(ah_bin())
        .envs(user_profile::user_profile_env(profile.path()))
        .args(["exec", "no-such-workflow-xyz"])
        .current_dir(repo_root())
        .reliable_output()
        .expect("run ah exec");
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("no-such-workflow-xyz") && stderr.contains("build-loop-driver"),
        "unhelpful error: {stderr}"
    );
}
