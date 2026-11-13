// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A generated artifact is validated before anything depends on it.
//!
//! Nothing checked what `ah research` and `ah spec` produced. `generateDocument`
//! wrote `result.content` verbatim; `writeCatalog` serialised whatever a
//! provider answered with; and `ah plan` validated its own output against a
//! six-substring probe of its own devising and then reported success. So the
//! first validator of a generated suite was whoever read it next — or, for a
//! plan, the campaign that tried to execute it days later.
//!
//! The three claims here are the ones the milestone names, and each one is
//! asserted against the SHIPPED code:
//!
//!  1. a deliberately malformed generated spec is REFUSED, and does not land
//!     under the name the rest of the suite refers to;
//!  2. an end-to-end `research → spec → plan` run produces a plan that passes
//!     `ah milestone check` — asserted on the gate's own exit status, run as a
//!     separate process against the file on disk;
//!  3. the `specs/<Project>/` segment is derived, proven by two projects
//!     producing distinct paths.
//!
//! HOW THE PROVIDER IS MOCKED, and only the provider (campaign policy, M14):
//! `drive-pipelines.cjs` imports the real `executeLoop` out of `ah-lib/dist`
//! and hands it a `LoopDeps` whose `ask` is scripted and whose `runAh` is the
//! real one. Everything else is the shipped path — the real templates, the real
//! writers, the real conformance gates — and `ah plan`'s own
//! `ah milestone check` gate really spawns `ah`.
//!
//! ONE FIXTURE IS NOT A FIXTURE, deliberately. M4 recorded the reason a test
//! like this had never been written: a scripted provider returns whatever the
//! fixture says, so gating the fixture pins the FIXTURE's conformance rather
//! than the generator's. The answer here is
//! `plan_skeleton_the_template_publishes_passes_the_gate`, whose scripted
//! provider answers with the ```org skeleton lifted out of the prompt it was
//! sent. The prompt is the rendered `milestone-planning.md`, so the answer is
//! the generator's own published contract with the generator's own
//! substitutions applied — and the test asks whether what the pipeline ASKS FOR
//! is what the pipeline's own gate ACCEPTS. Before M31 it was not: the template
//! never mentioned `* Introduction` or `:last_updated:`, both of which
//! `ah lint` requires, so every plan generated exactly as instructed was
//! refused by the gate.
//!
//! See `milestones/ah-workflow-commands.milestones.org` → M31.

#![allow(clippy::disallowed_methods)]

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/ah-cli has a workspace root two levels up")
        .to_path_buf()
}

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

fn driver_script() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/generated_artifact_conformance/drive-pipelines.cjs")
}

/// The compiled loops the driver imports.
///
/// A missing build is a FAILURE, not a skip — this suite exists to hold the
/// generation pipelines to their own formats, and a skip would report a green
/// run that held them to nothing. Same rule as
/// `milestone_parser_conformance.rs`, and for the same reason.
fn ah_lib_dist(root: &Path) -> PathBuf {
    let dist = root.join("ah-lib/dist/loops/rigid/plan.js");
    assert!(
        dist.exists(),
        "the ah-lib loops are not built at {}.\n\
         Build them with `just build-loop-driver` (or `cd ah-lib && npx tsc`).\n\
         This suite drives the real generation pipelines, so a missing build is a failure.",
        dist.display()
    );
    root.join("ah-lib")
}

/// One step's result, as the driver reports it.
struct StepResult {
    ok: bool,
    error: String,
    stdout: String,
}

/// Run the pipeline driver over a scripted script, returning one result per step.
fn drive(workdir: &Path, steps: Value) -> Vec<StepResult> {
    let root = repo_root();
    let ah_lib = ah_lib_dist(&root);

    let config_dir = tempfile::tempdir().expect("temp dir for the driver config");
    let config_path = config_dir.path().join("config.json");
    let config = json!({
        "ahLib": ah_lib.to_string_lossy(),
        "workdir": workdir.to_string_lossy(),
        "steps": steps,
    });
    std::fs::write(
        &config_path,
        serde_json::to_vec(&config).expect("serialise driver config"),
    )
    .expect("write the driver config");

    let output = Command::new("node")
        .arg(driver_script())
        .arg(&config_path)
        .env("AH_BIN", ah_bin())
        // The gate spawns `ah`, which must not pick up a developer's ambient
        // campaign server or overlay while doing so.
        .env_remove("AH_LIB_OVERLAY_DIR")
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL")
        .reliable_output()
        .expect("run the pipeline driver under node");

    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let parsed: Value = serde_json::from_str(&stdout).unwrap_or_else(|err| {
        panic!(
            "the driver did not produce JSON ({err}).\nstdout:\n{stdout}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stderr)
        )
    });
    if let Some(fatal) = parsed.get("fatal") {
        panic!("the pipeline driver failed before running any step:\n{fatal}");
    }

    parsed["steps"]
        .as_array()
        .expect("the driver reports a steps array")
        .iter()
        .map(|step| StepResult {
            ok: step["ok"].as_bool().unwrap_or(false),
            error: step["error"].as_str().unwrap_or_default().to_string(),
            stdout: step["stdout"].as_str().unwrap_or_default().to_string(),
        })
        .collect()
}

/// Run the real `ah milestone check` and report its exit status and output.
fn milestone_check(plan: &Path) -> (bool, String) {
    let output = Command::new(ah_bin())
        .args(["milestone", "check"])
        .arg(plan)
        .reliable_output()
        .expect("run `ah milestone check`");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    (output.status.success(), combined)
}

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

const PROJECT_GOAL: &str = "Build a task manager with offline-first sync";
/// `deriveProjectName` over `PROJECT_GOAL`: stopwords out, first three words.
/// This is `ah research`/`ah spec`'s project directory, NOT `ah plan`'s.
const PROJECT_DIR: &str = "specs/task-manager-offline-first";
/// Where `ah plan` puts a plan for `PROJECT_GOAL` with no `--output`/`--directory`.
///
/// Two independent derivations meet here, and they are deliberately different
/// from `PROJECT_DIR`:
///
/// * the directory is `--directory`, whose default is `milestones` — see the
///   option table in `specs/Iterative-Planning.md` and
///   `crates/ah-cli/src/plan.rs`. It is NOT the derived `specs/<Project>/`
///   segment, which only `ah research` and `ah spec` write under;
/// * the filename is `kebabStemFromGoal` per `specs/Iterative-Planning.md`
///   §"Output path": the leading verb `Build` is stripped and the stopwords
///   `a`/`with` dropped, leaving four substantive words — one more than
///   `deriveProjectName` keeps.
const PLAN_FILE: &str = "milestones/task-manager-offline-first-sync.milestones.org";

/// A discovery answer that conforms to `ah-lib/specs/Feature-Catalog.md`.
fn catalog_answer() -> String {
    serde_json::to_string(&json!([
        {
            "name": "Offline sync",
            "description": "Edits made offline reconcile on reconnect.",
            "priority": "P1",
            "complexity": "high",
            "acceptance_criteria": [
                "Edits queue while the device is offline",
                "The queue drains on reconnect",
                "Conflicting edits are surfaced to the user",
                "No edit is lost across a reconnect",
                "Sync state is visible in the UI"
            ],
            "origin": "developer"
        },
        {
            "name": "Audit log",
            "description": "Track who changed what and when.",
            "priority": "P3",
            "complexity": "medium",
            "depends_on": ["offline-sync"],
            "acceptance_criteria": [
                "Every write is recorded",
                "Entries name the actor",
                "Entries carry a timestamp",
                "The log is queryable by task",
                "The log is append-only"
            ],
            "origin": "agent"
        }
    ]))
    .expect("serialise the catalog answer")
}

/// A `Spec.md` answer covering what `spec-generation.md` asks for.
const SPEC_ANSWER: &str = r#"# Task Manager Specification

## Requirements

- Tasks have a title, a state and an owner.
- Edits made offline reconcile on reconnect.
- Every write is recorded in an audit log.

## Architecture

A local-first client with a sync engine, and a server-side reconciliation
service. The client keeps an append-only operation log; the server merges.

### Data Model

- `Task { id, title, state, owner, updated_at }`
- `AuditEntry { id, actor, action, at }`

### Technology Stack

TypeScript on both ends, SQLite on the client, Postgres on the server.

## API

- `GET /tasks` lists tasks.
- `POST /tasks` creates one.
- `POST /sync` exchanges operation logs.
"#;

// ---------------------------------------------------------------------------
// 1. A malformed generated spec is refused
// ---------------------------------------------------------------------------

/// A provider answer that is not a document: no headings, no structure, and
/// short enough that it is unmistakably a refusal rather than a draft. This is
/// what a rate-limited, refusing or truncated provider actually returns, and
/// before M31 it landed on disk as `Spec.md` with no complaint at all.
const MALFORMED_SPEC_ANSWER: &str =
    "I'm sorry, I can't help with that request. Please try rephrasing it.";

#[test]
fn a_malformed_generated_spec_is_refused_and_never_lands_under_its_own_name() {
    let tmp = tempfile::tempdir().expect("temp workspace");
    let steps = json!([{
        "loop": "spec",
        "argv": ["--quick", PROJECT_GOAL],
        "answers": [{ "content": MALFORMED_SPEC_ANSWER }],
    }]);
    let results = drive(tmp.path(), steps);
    let spec = &results[0];

    assert!(
        !spec.ok,
        "a provider refusal must not be accepted as a specification document.\n\
         stdout was:\n{}",
        spec.stdout
    );
    assert!(
        spec.error.contains("spec/empty"),
        "the refusal must name the rule it broke; error was:\n{}",
        spec.error
    );

    let written = tmp.path().join(PROJECT_DIR).join("Spec.md");
    assert!(
        !written.exists(),
        "a refused document must not land at {}, which is the name the suite index, the \
         refinement campaign and `ah plan --from-spec` all refer to",
        written.display()
    );
    let parked = tmp.path().join(PROJECT_DIR).join("Spec.md.rejected");
    assert!(
        parked.exists(),
        "the refused answer must be parked at {} — a failure that leaves no evidence \
         teaches nobody what went wrong",
        parked.display()
    );
    assert_eq!(
        std::fs::read_to_string(&parked).expect("read the parked answer").trim(),
        MALFORMED_SPEC_ANSWER,
        "the parked file must be what the provider actually said"
    );
}

/// The other three shapes of non-document, each refused by its own rule.
///
/// One case per rule rather than one case for "malformed", because a validator
/// that fires for the wrong reason is a validator nobody can trust the next
/// time it stays quiet.
#[test]
fn each_way_of_not_being_a_document_is_refused_by_its_own_rule() {
    let cases: [(&str, &str, &str); 3] = [
        (
            "whole-document-fenced",
            "spec/whole-document-fenced",
            "```markdown\n# Task Manager Specification\n\n## Requirements\n\n\
             Tasks have a title, a state and an owner, and edits made offline reconcile \
             on reconnect when the device comes back.\n\n## Architecture\n\nA local-first \
             client with a sync engine.\n\n## API\n\n- `GET /tasks`\n```",
        ),
        (
            "unrendered-template",
            "spec/unrendered-template",
            "# Task Manager Specification\n\n## Requirements\n\n{{PROJECT_DESCRIPTION}}\n\n\
             ## Architecture\n\nA local-first client with a sync engine and a server-side \
             reconciliation service that merges operation logs.\n\n## API\n\n- `GET /tasks` \
             lists tasks and `POST /sync` exchanges logs.\n",
        ),
        (
            "missing-section",
            "spec/missing-section",
            "# Task Manager Specification\n\n## Requirements\n\nTasks have a title, a state \
             and an owner. Edits made offline reconcile on reconnect, and every write is \
             recorded in an audit log that names the actor.\n\n## Rollout\n\nShip the client \
             first, then the server.\n",
        ),
    ];

    for (name, rule, answer) in cases {
        let tmp = tempfile::tempdir().expect("temp workspace");
        let steps = json!([{
            "loop": "spec",
            "argv": ["--quick", PROJECT_GOAL],
            "answers": [{ "content": answer }],
        }]);
        let results = drive(tmp.path(), steps);
        assert!(
            !results[0].ok,
            "case '{name}' must be refused; stdout was:\n{}",
            results[0].stdout
        );
        assert!(
            results[0].error.contains(rule),
            "case '{name}' must be refused by rule '{rule}', but the error was:\n{}",
            results[0].error
        );
        assert!(
            !tmp.path().join(PROJECT_DIR).join("Spec.md").exists(),
            "case '{name}' must not write Spec.md"
        );
    }
}

/// The complement, and it is not optional: a validator nobody can pass is a
/// validator that has stopped being about conformance.
#[test]
fn a_conforming_generated_spec_is_accepted() {
    let tmp = tempfile::tempdir().expect("temp workspace");
    let steps = json!([{
        "loop": "spec",
        "argv": ["--quick", PROJECT_GOAL],
        "answers": [{ "content": SPEC_ANSWER }],
    }]);
    let results = drive(tmp.path(), steps);
    assert!(
        results[0].ok,
        "a document covering what the template asks for must be accepted; error was:\n{}",
        results[0].error
    );
    assert!(tmp.path().join(PROJECT_DIR).join("Spec.md").exists());
}

// ---------------------------------------------------------------------------
// 2. A generated plan is gated through `ah milestone check`
// ---------------------------------------------------------------------------

#[test]
fn research_then_spec_then_plan_produces_a_plan_that_passes_milestone_check() {
    let tmp = tempfile::tempdir().expect("temp workspace");
    let features = format!("{PROJECT_DIR}/features");

    let plan_answer = std::fs::read_to_string(
        repo_root().join("crates/ah-cli/tests/generated_artifact_conformance/plan-answer.org"),
    )
    .expect("read the scripted plan answer");

    let steps = json!([
        {
            "loop": "research",
            "argv": ["--iterations=1", PROJECT_GOAL],
            "answers": [{ "content": format!("Here is the catalog.\n\n```json\n{}\n```\n", catalog_answer()) }],
        },
        {
            "loop": "spec",
            "argv": ["--quick", format!("--from-features={features}"), PROJECT_GOAL],
            "answers": [{ "content": SPEC_ANSWER }],
        },
        {
            "loop": "plan",
            "argv": [
                format!("--from-features={features}"),
                format!("--from-spec={PROJECT_DIR}"),
                PROJECT_GOAL,
            ],
            "answers": [{ "content": plan_answer }],
        },
    ]);

    let results = drive(tmp.path(), steps);
    assert_eq!(
        results.len(),
        3,
        "every stage of the pipeline must have run"
    );
    for (stage, result) in ["research", "spec", "plan"].iter().zip(&results) {
        assert!(
            result.ok,
            "the {stage} stage failed:\n{}\nstdout:\n{}",
            result.error, result.stdout
        );
    }

    // The catalog and the spec suite landed in the same project directory,
    // which is the point of deriving the segment at all.
    assert!(tmp.path().join(&features).join("Feature-Index.org").exists());
    assert!(tmp.path().join(PROJECT_DIR).join("Spec.md").exists());
    assert!(tmp.path().join(PROJECT_DIR).join("Authoritative-Requirements.md").exists());

    // The plan itself, gated by the loop AND, independently, here.
    let plan = tmp.path().join(PLAN_FILE);
    assert!(plan.exists(), "the plan must land at the inferred path");
    assert!(
        results[2].stdout.contains("Generated plan passes `ah milestone check`."),
        "the loop must gate its own output; stdout was:\n{}",
        results[2].stdout
    );

    let (passed, output) = milestone_check(&plan);
    assert!(
        passed,
        "`ah milestone check` refused the generated plan (exit status non-zero):\n{output}"
    );
    assert!(
        output.contains("All gates passed."),
        "the gate must report every gate passing; output was:\n{output}"
    );
}

/// The template's own published skeleton passes the template's own gate.
///
/// The scripted provider answers with the ```org block from the prompt it is
/// sent, so the fixture is not a fixture — it is the rendered
/// `milestone-planning.md`'s own contract, with `{{TODAY}}` already
/// substituted by the loop. This is the case that makes the gate about the
/// GENERATOR rather than about a hand-written answer: it fails the moment the
/// template asks for something `ah milestone check` refuses, which is exactly
/// the state the pipeline shipped in.
#[test]
fn plan_skeleton_the_template_publishes_passes_the_gate() {
    let tmp = tempfile::tempdir().expect("temp workspace");
    let steps = json!([{
        "loop": "plan",
        "argv": [PROJECT_GOAL],
        "answers": [{ "echoOrgBlock": true }],
    }]);
    let results = drive(tmp.path(), steps);
    assert!(
        results[0].ok,
        "a plan generated exactly as `ah-lib/workflows/milestone-planning.md` instructs must \
         pass `ah milestone check`. It did not:\n{}\nstdout:\n{}",
        results[0].error, results[0].stdout
    );

    let plan = tmp.path().join(PLAN_FILE);
    let (passed, output) = milestone_check(&plan);
    assert!(
        passed,
        "`ah milestone check` refused a plan built to the template's own skeleton:\n{output}"
    );
}

/// A plan that the gate refuses must fail the command, not be reported as done.
///
/// The answer below is the shape the generation template asked for BEFORE M31 —
/// a `* Document` drawer with `next_steps` / `current_milestone` /
/// `executive_summary`, no `:last_updated:` and no `* Introduction` at all —
/// which is also, verbatim, what
/// `tests/e2e-tests/loop-modes/scenarios/plan-single.yaml` described as
/// "deliberately a WELL FORMED org file". It is not: `ah lint` rejects it three
/// times over, and `ah plan` used to print "Plan generation complete." on it.
const PRE_M31_TEMPLATE_SHAPED_PLAN: &str = r#"#+TITLE: Task Manager Plan

* Document
  :PROPERTIES:
  :next_steps: Begin M0
  :current_milestone: M0
  :executive_summary: Offline-first task manager
  :END:

* Milestones

** M0: Bootstrap
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [ ] Repository skeleton

*** Verification
    - test_name: bootstrap_builds
      status: pending
"#;

#[test]
fn a_plan_the_gate_refuses_fails_the_command_and_stays_on_disk() {
    let tmp = tempfile::tempdir().expect("temp workspace");
    let steps = json!([{
        "loop": "plan",
        "argv": [PROJECT_GOAL],
        "answers": [{ "content": PRE_M31_TEMPLATE_SHAPED_PLAN }],
    }]);
    let results = drive(tmp.path(), steps);

    assert!(
        !results[0].ok,
        "`ah plan` must not report success on a plan `ah milestone check` refuses.\n\
         stdout was:\n{}",
        results[0].stdout
    );
    assert!(
        results[0].error.contains("ah milestone check"),
        "the failure must name the gate that refused it; error was:\n{}",
        results[0].error
    );

    // Written anyway, and that is deliberate: a generation run is expensive and
    // a rejected plan is repairable. What must not survive is the report of
    // success.
    let plan = tmp.path().join(PLAN_FILE);
    assert!(
        plan.exists(),
        "the refused plan must stay on disk so it can be repaired"
    );
    let (passed, output) = milestone_check(&plan);
    assert!(
        !passed,
        "the gate must independently refuse it too:\n{output}"
    );
    assert!(
        output.contains("Missing required section: * Introduction")
            || output.contains("Introduction"),
        "the gate's own diagnosis must be visible:\n{output}"
    );

    // And the in-pipeline validator must have said the same thing at generation
    // time rather than leaving the gate to be the first to notice.
    assert!(
        results[0].stdout.contains("Missing * Introduction section"),
        "`validateMilestonesOutput` must report what the gate will refuse; stdout was:\n{}",
        results[0].stdout
    );
}

// ---------------------------------------------------------------------------
// 3. The `specs/<Project>/` segment is derived
// ---------------------------------------------------------------------------

/// Two projects, one working tree, distinct paths — for BOTH commands.
///
/// The convention `specs/<Project>/` was documented in
/// `specs/CLI.md` and `ah-lib/specs/Feature-Catalog.md` and implemented
/// by neither command: `ah spec` defaulted to `specs/<Project>/` and
/// `ah research` to a flat `specs/features/` with no project segment at all. A
/// flat catalog directory is not a cosmetic difference — two projects
/// discovered in one tree wrote their feature files into each other, and the
/// second run's `Feature-Index.org` replaced the first's outright.
#[test]
fn two_projects_produce_two_distinct_project_directories() {
    let tmp = tempfile::tempdir().expect("temp workspace");
    let a = "Build a task manager with offline-first sync";
    let b = "Build a photo gallery with shared albums";

    let steps = json!([
        { "loop": "research", "argv": ["--iterations=1", a],
          "answers": [{ "content": format!("```json\n{}\n```", catalog_answer()) }] },
        { "loop": "research", "argv": ["--iterations=1", b],
          "answers": [{ "content": format!("```json\n{}\n```", catalog_answer()) }] },
        { "loop": "spec", "argv": ["--quick", a], "answers": [{ "content": SPEC_ANSWER }] },
        { "loop": "spec", "argv": ["--quick", b], "answers": [{ "content": SPEC_ANSWER }] },
    ]);

    let results = drive(tmp.path(), steps);
    for (index, result) in results.iter().enumerate() {
        assert!(result.ok, "step {index} failed:\n{}", result.error);
    }

    let first = tmp.path().join("specs/task-manager-offline-first");
    let second = tmp.path().join("specs/photo-gallery-shared");
    assert_ne!(first, second);

    for (label, dir) in [("first", &first), ("second", &second)] {
        assert!(
            dir.join("features/Feature-Index.org").exists(),
            "the {label} project's catalog must be at {}/features/",
            dir.display()
        );
        assert!(
            dir.join("Spec.md").exists(),
            "the {label} project's spec suite must be at {}",
            dir.display()
        );
        assert!(
            dir.join("Authoritative-Requirements.md").exists(),
            "the {label} project's Tier-1 document must sit at its own spec root, not at a \
             shared one"
        );
    }

    // Nothing landed at the old flat locations, which is what made two projects
    // in one tree collide.
    assert!(
        !tmp.path().join("specs/features").exists(),
        "the flat `specs/features/` catalog directory must be gone"
    );
    assert!(
        !tmp.path().join("specs/Authoritative-Requirements.md").exists(),
        "the Tier-1 document must not land at a project-less spec root"
    );
}

// ---------------------------------------------------------------------------
// 4. The feature-catalog validator
// ---------------------------------------------------------------------------

/// A provider answer whose `:priority:` and `:complexity:` are outside the
/// vocabularies `ah-lib/specs/Feature-Catalog.md` defines.
///
/// This is not hypothetical: it is what
/// `tests/e2e-tests/loop-modes/scenarios/research-discovery.yaml` scripted
/// until M31 — `"priority": "P0"` (there is no P0) and `"complexity": "large"`
/// (the scale is trivial/low/medium/high/very_high). Both reached disk verbatim,
/// where `consolidateSweep` ranks priorities against each other and `ah plan` is
/// instructed to order milestones by them.
#[test]
fn a_catalog_outside_the_formats_vocabulary_is_refused() {
    let tmp = tempfile::tempdir().expect("temp workspace");
    let answer = serde_json::to_string(&json!([{
        "name": "Offline sync",
        "description": "Edits made offline reconcile on reconnect.",
        "priority": "P0",
        "complexity": "large",
        "acceptance_criteria": ["Edits queue offline", "Queue drains on reconnect"],
        "origin": "developer"
    }]))
    .expect("serialise the answer");

    let steps = json!([{
        "loop": "research",
        "argv": ["--iterations=1", PROJECT_GOAL],
        "answers": [{ "content": format!("```json\n{answer}\n```") }],
    }]);
    let results = drive(tmp.path(), steps);

    assert!(
        !results[0].ok,
        "a catalog with an unrankable priority and an unorderable complexity must not be \
         reported as a successful discovery.\nstdout:\n{}",
        results[0].stdout
    );
    assert!(
        results[0].error.contains("feature/priority-vocabulary"),
        "`:priority: P0` must be named; error was:\n{}",
        results[0].error
    );
    assert!(
        results[0].error.contains("feature/complexity-vocabulary"),
        "`:complexity: large` must be named; error was:\n{}",
        results[0].error
    );

    // The catalog is still on disk: the sweep cost several provider round trips
    // and the defect is a two-token repair.
    assert!(
        tmp.path().join(PROJECT_DIR).join("features/offline-sync.org").exists(),
        "the catalog must be written before it is gated, so it can be repaired"
    );
}

/// A dangling `:depends_on:` is an ordering constraint that silently stopped
/// applying, so it refuses rather than warns.
#[test]
fn a_catalog_with_a_dependency_on_nothing_is_refused() {
    let tmp = tempfile::tempdir().expect("temp workspace");
    let answer = serde_json::to_string(&json!([{
        "name": "Audit log",
        "description": "Track who changed what and when.",
        "priority": "P3",
        "complexity": "medium",
        "depends_on": ["user-authentication"],
        "acceptance_criteria": ["Every write is recorded", "Entries name the actor"],
        "origin": "agent"
    }]))
    .expect("serialise the answer");

    let steps = json!([{
        "loop": "research",
        "argv": ["--iterations=1", PROJECT_GOAL],
        "answers": [{ "content": format!("```json\n{answer}\n```") }],
    }]);
    let results = drive(tmp.path(), steps);

    assert!(!results[0].ok, "stdout:\n{}", results[0].stdout);
    assert!(
        results[0].error.contains("catalog/dangling-dependency"),
        "error was:\n{}",
        results[0].error
    );
}
