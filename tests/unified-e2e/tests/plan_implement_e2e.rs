// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E tests for `ah plan` and `ah implement` commands.
//!
//! These tests verify the milestone plan/implement pipeline WITHOUT requiring
//! real AI providers. They use pre-made `.milestones.org` files and test
//! through the CLI binary (`ah`) to exercise the real user experience.
//!
//! Test categories:
//! - Plan output validation (parsing, structure)
//! - Implement dry-run (argument parsing, milestone selection)
//! - Milestone status updates (file-level roundtrip)
//! - Milestone check integration (lint + completeness gates)

use ah_process_output::ReliableOutput;
use std::path::PathBuf;
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// Helper: find the `ah` binary
// ---------------------------------------------------------------------------

fn ah_binary_path() -> Option<PathBuf> {
    // Cargo sets CARGO_BIN_EXE_ah when `ah` is a dependency bin of this test
    // package; honor it first because it already tracks CARGO_TARGET_DIR.
    if let Some(bin) = option_env!("CARGO_BIN_EXE_ah") {
        let p = PathBuf::from(bin);
        if p.exists() {
            return Some(p);
        }
    }

    // Otherwise look under the Cargo target directory, honoring
    // CARGO_TARGET_DIR (relative values resolve against the workspace root)
    // so a relocated build directory is still found.
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo_root = manifest_dir.parent().and_then(|p| p.parent()).unwrap_or(&manifest_dir);
    let target_dir = match std::env::var_os("CARGO_TARGET_DIR") {
        Some(dir) => {
            let path = PathBuf::from(dir);
            if path.is_absolute() {
                path
            } else {
                repo_root.join(path)
            }
        }
        None => repo_root.join("target"),
    };

    let debug_path = target_dir.join("debug/ah");
    if debug_path.exists() {
        return Some(debug_path);
    }

    // Try release build
    let release_path = target_dir.join("release/ah");
    if release_path.exists() {
        return Some(release_path);
    }

    // Fall back to PATH
    which::which("ah").ok()
}

/// Skip the test gracefully if the `ah` binary is not available.
macro_rules! require_ah_binary {
    () => {
        match ah_binary_path() {
            Some(p) => p,
            None => {
                // Silently skip — the test name makes the reason obvious,
                // and println!/eprintln! are disallowed by workspace clippy config.
                return;
            }
        }
    };
}

// ---------------------------------------------------------------------------
// Sample milestone plan constants
// ---------------------------------------------------------------------------

const SIMPLE_PLAN: &str = r#"#+TITLE: Test Plan
#+PROPERTY: current_milestone M0

* Document
  :PROPERTIES:
  :next_steps: Begin M0
  :last_updated: 2026-04-27
  :current_milestone: M0
  :executive_summary: Test plan for E2E verification
  :END:

* Milestones

** M0: Project Setup
   :PROPERTIES:
   :status: planned
   :depends_on:
   :END:

*** Deliverables
    - [ ] Initialize project structure
    - [ ] Set up build system

*** Verification
    - test_name: smoke_build
      description: Project builds successfully
      status: pending

** M1: Core Implementation
   :PROPERTIES:
   :status: planned
   :depends_on: M0
   :END:

*** Deliverables
    - [ ] Implement main module
    - [ ] Write unit tests

*** Verification
    - test_name: test_main_module
      description: Main module passes tests
      status: pending
"#;

/// A plan where M0 is completed (all deliverables checked, verification passed)
/// so `ah milestone check` should pass its gates.
const VALID_PLAN: &str = r#"#+TITLE: Valid Test Plan

* Document
  :PROPERTIES:
  :next_steps: Begin M1
  :last_updated: 2026-04-27
  :current_milestone: M1
  :executive_summary: Plan with a completed M0 for check validation
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Validate the milestone checker against a known-good plan
  :related_specs: specs/Status-Files.md
  :END:

* Milestones

** M0: Bootstrap
   :PROPERTIES:
   :status: completed
   :depends_on:
   :END:

*** Deliverables
    - [x] Initialize repository
    - [x] Configure CI pipeline

*** Verification
    - test_name: test_bootstrap
      description: Project initializes
      status: passed

** M1: Next Phase
   :PROPERTIES:
   :status: planned
   :depends_on: M0
   :END:

*** Deliverables
    - [ ] Implement feature A
    - [ ] Add tests

*** Verification
    - test_name: test_feature_a
      description: Feature A works
      status: pending
"#;

// ---------------------------------------------------------------------------
// Test 1: Plan output structure validation
// ---------------------------------------------------------------------------

/// Verifies that a pre-made milestones file has valid structure that `ah`
/// tools can parse correctly by running `ah milestone list` against it.
#[tokio::test]
async fn plan_implement_plan_produces_valid_output() {
    let ah = require_ah_binary!();

    let workspace = TempDir::new().unwrap();

    // Create a feature catalog for input context
    let features_dir = workspace.path().join("specs/features");
    std::fs::create_dir_all(&features_dir).unwrap();
    std::fs::write(
        features_dir.join("user-auth.org"),
        r#"#+TITLE: User Authentication
* Feature
  :PROPERTIES:
  :status: proposed
  :priority: P1
  :complexity: medium
  :depends_on:
  :END:
Email and OAuth login with session management.
* Acceptance Criteria
- [ ] Users can register with email
- [ ] OAuth login with Google
"#,
    )
    .unwrap();

    // Write a pre-made milestones file (simulating what `ah plan` would generate)
    let plan_path = workspace.path().join("plan.milestones.org");
    std::fs::write(&plan_path, SIMPLE_PLAN).unwrap();

    // Verify the file is parseable by `ah milestone list`
    let output = std::process::Command::new(&ah)
        .arg("milestone")
        .arg("list")
        .arg(&plan_path)
        .reliable_output()
        .expect("Failed to run ah milestone list");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        output.status.success(),
        "ah milestone list failed: stdout={stdout}\nstderr={stderr}"
    );

    // Verify both milestones appear in the listing
    assert!(
        stdout.contains("M0"),
        "Listing should show M0. Got: {stdout}"
    );
    assert!(
        stdout.contains("M1"),
        "Listing should show M1. Got: {stdout}"
    );
    assert!(
        stdout.contains("Project Setup"),
        "Listing should show M0 title. Got: {stdout}"
    );
    assert!(
        stdout.contains("Core Implementation"),
        "Listing should show M1 title. Got: {stdout}"
    );

    // Verify the plan file has the expected org-mode structure
    let content = std::fs::read_to_string(&plan_path).unwrap();
    assert!(content.contains("#+TITLE:"), "Should have org-mode title");
    assert!(
        content.contains("* Milestones"),
        "Should have Milestones section"
    );
    assert!(
        content.contains("*** Deliverables"),
        "Should have Deliverables sub-section"
    );
    assert!(
        content.contains("*** Verification"),
        "Should have Verification sub-section"
    );
}

// ---------------------------------------------------------------------------
// Test 2: `ah implement --dry-run` via CLI
// ---------------------------------------------------------------------------

/// Verifies that `ah implement --dry-run` correctly parses a milestones file
/// and displays the execution plan without launching any agents.
#[tokio::test]
async fn plan_implement_dry_run() {
    let ah = require_ah_binary!();

    let workspace = TempDir::new().unwrap();

    // Write a milestones file
    let plan_path = workspace.path().join("plan.milestones.org");
    std::fs::write(&plan_path, SIMPLE_PLAN).unwrap();

    // Run `ah implement --dry-run --file <path>`
    let output = std::process::Command::new(&ah)
        .arg("implement")
        .arg("--file")
        .arg(&plan_path)
        .arg("--dry-run")
        .reliable_output()
        .expect("Failed to run ah implement");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        output.status.success(),
        "ah implement --dry-run failed:\nstdout: {stdout}\nstderr: {stderr}"
    );

    // Dry run should display milestone info
    assert!(
        stdout.contains("M0"),
        "Dry-run should show M0. Got: {stdout}"
    );
    assert!(
        stdout.contains("M1"),
        "Dry-run should show M1. Got: {stdout}"
    );
    assert!(
        stdout.contains("Deliverables") || stdout.contains("deliverable"),
        "Dry-run should show deliverables. Got: {stdout}"
    );

    // Should NOT actually launch agents
    assert!(
        stdout.contains("Dry Run") || stdout.contains("dry run") || stdout.contains("dry-run"),
        "Output should indicate this is a dry run. Got: {stdout}"
    );
}

// ---------------------------------------------------------------------------
// Test 3: `ah implement --dry-run` with milestone selector
// ---------------------------------------------------------------------------

/// Verifies that `ah implement --dry-run M1` only shows the selected milestone.
#[tokio::test]
async fn plan_implement_dry_run_with_selector() {
    let ah = require_ah_binary!();

    let workspace = TempDir::new().unwrap();
    let plan_path = workspace.path().join("plan.milestones.org");
    std::fs::write(&plan_path, SIMPLE_PLAN).unwrap();

    // Run `ah implement M1 --dry-run --file <path>`
    let output = std::process::Command::new(&ah)
        .arg("implement")
        .arg("M1")
        .arg("--file")
        .arg(&plan_path)
        .arg("--dry-run")
        .reliable_output()
        .expect("Failed to run ah implement");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        output.status.success(),
        "ah implement M1 --dry-run failed:\nstdout: {stdout}\nstderr: {stderr}"
    );

    // Should show M1
    assert!(
        stdout.contains("M1"),
        "Dry-run with M1 selector should show M1. Got: {stdout}"
    );

    // Should show "1 milestone(s)" or "Step 1 of 1" (only one selected)
    assert!(
        stdout.contains("1 of 1") || stdout.contains("1 milestone"),
        "Should indicate only 1 milestone selected. Got: {stdout}"
    );
}

// ---------------------------------------------------------------------------
// Test 4: `ah implement --dry-run` with --remote-server flag
// ---------------------------------------------------------------------------

/// Verifies that `ah implement --dry-run --remote-server` parses the flag
/// correctly. The dry-run path does not actually connect to the server, but
/// this confirms the argument is accepted without error.
#[tokio::test]
async fn plan_implement_dry_run_with_remote_server() {
    let ah = require_ah_binary!();

    let workspace = TempDir::new().unwrap();
    let plan_path = workspace.path().join("plan.milestones.org");
    std::fs::write(&plan_path, SIMPLE_PLAN).unwrap();

    let output = std::process::Command::new(&ah)
        .arg("implement")
        .arg("--file")
        .arg(&plan_path)
        .arg("--remote-server")
        .arg("http://127.0.0.1:9999")
        .arg("--dry-run")
        .reliable_output()
        .expect("Failed to run ah implement");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        output.status.success(),
        "ah implement --dry-run --remote-server failed:\nstdout: {stdout}\nstderr: {stderr}"
    );

    assert!(
        stdout.contains("M0"),
        "Should display milestones even with --remote-server. Got: {stdout}"
    );
}

// ---------------------------------------------------------------------------
// Test 5: Milestone status update roundtrip via `ah milestone status`
// ---------------------------------------------------------------------------

/// Verifies that `ah milestone status` can read the milestones file and
/// display current progress information.
#[tokio::test]
async fn plan_implement_milestone_status_display() {
    let ah = require_ah_binary!();

    let workspace = TempDir::new().unwrap();
    let plan_path = workspace.path().join("plan.milestones.org");
    std::fs::write(&plan_path, SIMPLE_PLAN).unwrap();

    let output = std::process::Command::new(&ah)
        .arg("milestone")
        .arg("status")
        .arg(&plan_path)
        .reliable_output()
        .expect("Failed to run ah milestone status");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        output.status.success(),
        "ah milestone status failed:\nstdout: {stdout}\nstderr: {stderr}"
    );

    // Should show progress information
    assert!(
        stdout.contains("progress") || stdout.contains("Progress") || stdout.contains("milestone"),
        "Should display progress info. Got: {stdout}"
    );

    // Should reference the file
    assert!(
        stdout.contains("milestones.org") || stdout.contains("plan"),
        "Should reference the milestones file. Got: {stdout}"
    );
}

// ---------------------------------------------------------------------------
// Test 6: `ah milestone check` integration with a valid plan
// ---------------------------------------------------------------------------

/// Verifies that `ah milestone check` passes for a well-formed milestones
/// file where completed milestones have all deliverables checked and
/// verifications passed.
#[tokio::test]
async fn plan_implement_milestone_check_integration() {
    let ah = require_ah_binary!();

    let workspace = TempDir::new().unwrap();
    let plan_path = workspace.path().join("test.milestones.org");
    std::fs::write(&plan_path, VALID_PLAN).unwrap();

    // Run `ah milestone check <file>`
    let output = std::process::Command::new(&ah)
        .arg("milestone")
        .arg("check")
        .arg(&plan_path)
        .reliable_output()
        .expect("Failed to run ah milestone check");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        output.status.success(),
        "ah milestone check failed for a valid plan:\nstdout: {stdout}\nstderr: {stderr}"
    );

    // Should indicate checks passed
    assert!(
        stdout.contains("PASS") || stdout.contains("pass") || stdout.contains("passed"),
        "Check output should indicate PASS. Got: {stdout}"
    );
}

// ---------------------------------------------------------------------------
// Test 7: `ah milestone check` fails for incomplete plan
// ---------------------------------------------------------------------------

/// Verifies that `ah milestone check` detects when a "completed" milestone
/// has unchecked deliverables.
#[tokio::test]
async fn plan_implement_milestone_check_rejects_incomplete() {
    let ah = require_ah_binary!();

    let workspace = TempDir::new().unwrap();
    let plan_path = workspace.path().join("bad.milestones.org");

    // Create a plan where M0 is "completed" but has unchecked deliverables
    let bad_plan = r#"#+TITLE: Incomplete Plan

* Document
  :PROPERTIES:
  :current_milestone: M0
  :END:

* Milestones

** M0: Incomplete Milestone
   :PROPERTIES:
   :status: completed
   :END:

*** Deliverables
    - [x] Done task
    - [ ] NOT done task

*** Verification
    - test_name: test_something
      description: A test
      status: passed
"#;
    std::fs::write(&plan_path, bad_plan).unwrap();

    let output = std::process::Command::new(&ah)
        .arg("milestone")
        .arg("check")
        .arg(&plan_path)
        .reliable_output()
        .expect("Failed to run ah milestone check");

    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);

    // The check should fail because M0 is "completed" with unchecked deliverables
    assert!(
        !output.status.success(),
        "ah milestone check should FAIL for incomplete plan.\nstdout: {stdout}\nstderr: {stderr}"
    );

    // Output should mention the unchecked deliverable
    let combined = format!("{stdout}{stderr}");
    assert!(
        combined.contains("FAIL")
            || combined.contains("unchecked")
            || combined.contains("NOT done"),
        "Output should indicate failure reason. Got:\nstdout: {stdout}\nstderr: {stderr}"
    );
}

// ---------------------------------------------------------------------------
// Test 8: `ah milestone create` generates a valid file
// ---------------------------------------------------------------------------

/// Verifies that `ah milestone create` produces a well-formed milestones
/// file that can then be parsed by `ah milestone list`.
#[tokio::test]
async fn plan_implement_milestone_create_then_list() {
    let ah = require_ah_binary!();

    let workspace = TempDir::new().unwrap();
    let output_dir = workspace.path().join("specs/Public");

    // Create a new milestone file
    let create_output = std::process::Command::new(&ah)
        .arg("milestone")
        .arg("create")
        .arg("my-project")
        .arg("--dir")
        .arg(&output_dir)
        .arg("--milestones")
        .arg("3")
        .reliable_output()
        .expect("Failed to run ah milestone create");

    let stdout = String::from_utf8_lossy(&create_output.stdout);
    let stderr = String::from_utf8_lossy(&create_output.stderr);

    assert!(
        create_output.status.success(),
        "ah milestone create failed:\nstdout: {stdout}\nstderr: {stderr}"
    );

    // Verify the file was created
    let created_path = output_dir.join("my-project.milestones.org");
    assert!(
        created_path.exists(),
        "Milestone file should have been created at {}",
        created_path.display()
    );

    // Read it back and verify structure
    let content = std::fs::read_to_string(&created_path).unwrap();
    assert!(content.contains("#+TITLE:"), "Should have org-mode title");
    assert!(
        content.contains("* Milestones"),
        "Should have Milestones heading"
    );
    assert!(content.contains("** M0:"), "Should have M0");
    assert!(content.contains("** M1:"), "Should have M1");
    assert!(content.contains("** M2:"), "Should have M2");

    // Now verify `ah milestone list` can parse the created file
    let list_output = std::process::Command::new(&ah)
        .arg("milestone")
        .arg("list")
        .arg(&created_path)
        .reliable_output()
        .expect("Failed to run ah milestone list on created file");

    let list_stdout = String::from_utf8_lossy(&list_output.stdout);
    let list_stderr = String::from_utf8_lossy(&list_output.stderr);

    assert!(
        list_output.status.success(),
        "ah milestone list on created file failed:\nstdout: {list_stdout}\nstderr: {list_stderr}"
    );

    assert!(
        list_stdout.contains("M0"),
        "List output should contain M0. Got: {list_stdout}"
    );
    assert!(
        list_stdout.contains("M1"),
        "List output should contain M1. Got: {list_stdout}"
    );
    assert!(
        list_stdout.contains("M2"),
        "List output should contain M2. Got: {list_stdout}"
    );
}

// ---------------------------------------------------------------------------
// Test 9: `ah implement` rejects empty milestones file
// ---------------------------------------------------------------------------

/// Verifies that `ah implement` produces a clear error when the milestones
/// file contains no milestones.
#[tokio::test]
async fn plan_implement_rejects_empty_milestones() {
    let ah = require_ah_binary!();

    let workspace = TempDir::new().unwrap();
    let plan_path = workspace.path().join("empty.milestones.org");

    // Create a file with no milestones
    std::fs::write(
        &plan_path,
        "#+TITLE: Empty Plan\n\n* Document\n\n* Milestones\n",
    )
    .unwrap();

    let output = std::process::Command::new(&ah)
        .arg("implement")
        .arg("--file")
        .arg(&plan_path)
        .arg("--dry-run")
        .reliable_output()
        .expect("Failed to run ah implement");

    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);

    assert!(
        !output.status.success(),
        "ah implement should fail with empty milestones.\nstdout: {stdout}\nstderr: {stderr}"
    );

    let combined = format!("{stdout}{stderr}");
    assert!(
        combined.contains("No milestones") || combined.contains("no milestones"),
        "Error should mention no milestones found. Got:\nstdout: {stdout}\nstderr: {stderr}"
    );
}

// ---------------------------------------------------------------------------
// Test 10: every Axis-A loop mode dispatches through the workflow engine
// ---------------------------------------------------------------------------

/// `ah implement --loop rigid|smart|agentic|program --dry-run` must reach the
/// Generalized Workflow Engine, run THAT MODE'S loop script, and render THAT
/// MODE'S driver prompt — without launching anything.
///
/// Before M10 of `ah-workflow-commands.milestones.org`, `ah implement` had no
/// hand-off to the engine at all: `smart` and `program` were driver strategies
/// with no workflow-engine script behind them, so the loop body — the part an
/// operator most wants to change — was the part they could not.
///
/// Each mode is asserted on something only that mode produces, so a router that
/// collapsed two modes onto one script would fail here rather than pass by
/// printing a shared header:
///   - rigid/smart print the phase line and the implementation prompt;
///   - agentic prints the supervising-agent playbook;
///   - program prints the authoring prompt AND names the artifact it persists.
#[tokio::test]
async fn plan_implement_every_loop_mode_dry_runs_through_the_workflow_engine() {
    let ah = require_ah_binary!();

    let workspace = TempDir::new().unwrap();
    let plan_path = workspace.path().join("plan.milestones.org");
    std::fs::write(&plan_path, SIMPLE_PLAN).unwrap();

    for (mode, script, marker) in [
        (
            "rigid",
            "loops/rigid/implement.js",
            "implementation -> coordinator",
        ),
        (
            "smart",
            "loops/smart/implement.js",
            "implementation -> coordinator",
        ),
        (
            "agentic",
            "loops/agentic/implement.js",
            "You are the supervising agent",
        ),
        (
            "program",
            "loops/program/implement.js",
            "Author the loop program (Transparent Mode)",
        ),
    ] {
        let output = std::process::Command::new(&ah)
            .arg("implement")
            .arg("--file")
            .arg(&plan_path)
            .arg("--loop")
            .arg(mode)
            .arg("--dry-run")
            .current_dir(workspace.path())
            .reliable_output()
            .unwrap_or_else(|e| panic!("failed to run ah implement --loop {mode}: {e}"));

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        // A workspace with no compiled `ah-lib/dist` cannot route anywhere; say
        // so once rather than failing four times on a build artifact.
        assert!(
            !stderr.contains("Run `just build-loop-driver`"),
            "the workflow scripts are not compiled; run `just build-loop-driver`"
        );
        assert!(
            output.status.success(),
            "ah implement --loop {mode} --dry-run failed:\nstdout: {stdout}\nstderr: {stderr}"
        );

        // It went through the engine, and to this mode's own loop script. The
        // engine announces the script it yields to, which is what makes the
        // dispatch observable from outside.
        let normalized = stdout.replace('\\', "/");
        assert!(
            normalized.contains(script),
            "--loop {mode} did not reach {script}:\n{stdout}"
        );
        assert!(
            stdout.contains(marker),
            "--loop {mode} did not render its own driver prompt:\n{stdout}"
        );
        // The fixed-loop modes preview the plan milestone by milestone. The
        // agentic campaign has no per-milestone plan to preview — the supervisor
        // picks the next one itself — so what it must carry instead is the path
        // to the plan it was pointed at.
        if mode == "agentic" {
            assert!(
                normalized.contains("plan.milestones.org"),
                "the agentic playbook must name the plan it drives:\n{stdout}"
            );
        } else {
            assert!(stdout.contains("M0"), "--loop {mode} lost M0:\n{stdout}");
            assert!(stdout.contains("M1"), "--loop {mode} lost M1:\n{stdout}");
        }
        assert!(
            stdout.contains("no agent"),
            "--loop {mode} must state that nothing was launched:\n{stdout}"
        );
    }

    // Nothing was launched, so nothing was written: no supervisor launch
    // request, no authored program, no per-iteration artifacts. A `--dry-run`
    // that left a `.ah/` behind would have done work it promised not to.
    assert!(
        !workspace.path().join(".ah").exists(),
        "a dry run must not create .ah/"
    );
}

// ---------------------------------------------------------------------------
// Test 11: the milestone selector is resolved once, in ah-lib
// ---------------------------------------------------------------------------

/// A selector that names no milestone in the plan must fail, and must fail the
/// same way for every loop mode.
///
/// The selector is resolved by `@agent-harbor/workflow-sdk`'s `selectMilestones`
/// on the ah-lib side. `ah implement` still reads the plan — to decide whether
/// there is a campaign at all, and which driver runs it — but it deliberately
/// does NOT re-validate the selector, because two resolvers can disagree about
/// which milestones a run covers.
#[tokio::test]
async fn plan_implement_rejects_an_unknown_selector_in_every_mode() {
    let ah = require_ah_binary!();

    let workspace = TempDir::new().unwrap();
    let plan_path = workspace.path().join("plan.milestones.org");
    std::fs::write(&plan_path, SIMPLE_PLAN).unwrap();

    for mode in ["rigid", "smart", "program"] {
        let output = std::process::Command::new(&ah)
            .arg("implement")
            .arg("M99")
            .arg("--file")
            .arg(&plan_path)
            .arg("--loop")
            .arg(mode)
            .arg("--dry-run")
            .current_dir(workspace.path())
            .reliable_output()
            .expect("Failed to run ah implement");

        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            !output.status.success(),
            "--loop {mode} accepted a milestone that is not in the plan:\n{combined}"
        );
        assert!(
            combined.contains("No such milestone"),
            "--loop {mode} must name the missing milestone:\n{combined}"
        );
    }
}

// ---------------------------------------------------------------------------
// Test 12: `ah implement --dry-run` on a plan of production size
// ---------------------------------------------------------------------------

/// `ah implement --dry-run` must work on the plan file this campaign is
/// written in — 450 KB of org — and name the milestone it would run.
///
/// This is the M28 regression. Every other test on this page uses `SIMPLE_PLAN`,
/// a fixture a few hundred bytes long, and that is precisely how `ah implement`
/// shipped, marked complete, unable to read any real campaign file:
///
///   $ ah implement --dry-run --agent claude \
///       milestones/ah-workflow-commands.milestones.org M24
///   Error in rigid implement loop: Maximum call stack size exceeded
///
/// The overflow was in the TypeScript org parser the loop drivers load, which
/// recursed once per token; the threshold sat near 95 KB, so nineteen of the
/// eighty-four plans in `specs/` were over it. The fixture here is a
/// checked-in file rather than a generated one on purpose: a generated fixture
/// is a size someone chose, and the size that broke this was the size the
/// repository already had.
#[tokio::test]
async fn plan_implement_dry_run_on_a_production_size_plan() {
    let ah = require_ah_binary!();

    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("tests/unified-e2e sits two levels below the workspace root")
        .to_path_buf();
    let plan_path = repo_root.join("milestones/ah-workflow-commands.milestones.org");
    assert!(
        plan_path.exists(),
        "the campaign plan is missing at {}",
        plan_path.display()
    );
    let size = std::fs::metadata(&plan_path).unwrap().len();
    assert!(
        size > 400_000,
        "this test is about a plan of production size; {} is only {size} bytes",
        plan_path.display()
    );

    let output = std::process::Command::new(&ah)
        .arg("implement")
        .arg("--dry-run")
        .arg("--agent")
        .arg("claude")
        .arg(&plan_path)
        .arg("M24")
        .current_dir(&repo_root)
        .reliable_output()
        .expect("Failed to run ah implement");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let combined = format!("{stdout}{stderr}");

    assert!(
        !combined.contains("Maximum call stack size exceeded"),
        "the parser overflowed on a 450 KB plan:\n{combined}"
    );
    assert!(
        output.status.success(),
        "ah implement --dry-run failed on a production-size plan:\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stdout.contains("Milestone: M24"),
        "the dry run must name the milestone it would implement:\n{stdout}"
    );
    assert!(
        stdout.contains("Milestones to implement: 1"),
        "the selector must resolve to exactly the milestone asked for:\n{stdout}"
    );
}

// ---------------------------------------------------------------------------
// The amended phase ordering: the first mockup ahead of Phase 4
// ---------------------------------------------------------------------------

/// Poll `probe` until it yields a value, failing with `diagnostics` after
/// `timeout`.
fn wait_for<T>(
    what: &str,
    timeout: std::time::Duration,
    mut probe: impl FnMut() -> Option<T>,
    diagnostics: impl Fn() -> String,
) -> T {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if let Some(value) = probe() {
            return value;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out after {timeout:?} waiting for {what}\n{}",
            diagnostics()
        );
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
}

/// An RFC 3339 timestamp off the daemon, as a comparable instant.
fn instant(value: &serde_json::Value, what: &str) -> chrono::DateTime<chrono::FixedOffset> {
    let text = value.as_str().unwrap_or_else(|| panic!("{what} carries no timestamp: {value}"));
    chrono::DateTime::parse_from_rfc3339(text)
        .unwrap_or_else(|error| panic!("{what} timestamp {text:?} is not RFC 3339: {error}"))
}

/// A driven campaign produces its first mockup concurrently with Phase 1
/// research and ahead of Phase 4, and the later Storybook mockups still appear.
///
/// Runs `ah exec design-first` — the research-first workflow in the amended
/// order — with a real agent against the mocked LLM provider
/// (`scenarios/design-first-mockup.yaml`), through the loop-mode harness's
/// private daemon. The test answers the two questions the campaign asks over
/// REST, then reads the ordering off the substrate, not off the loop's output:
/// the mockup's agent and the research agents were talking to the model at the
/// same time (their requests interleave in the order the provider received
/// them), the daemon has exactly one mockup session beside one research session
/// per facet, the mockup question was raised before the Phase 4 prioritization
/// question, the plan session ran only after both, and the plan the campaign accepted stands up Storybook in
/// an early milestone whose first story is the agreed mockup — which the plan
/// prompt the provider received asked for. Fails if amending the phase
/// ordering either leaves the mockup last or drops the mockups later phases
/// produce.
///
/// @tag fanout
/// @tag e2e
/// @spec specs/Design-First-Product-Development.md
/// @spec specs/Long-Horizon-Task-Execution.md
#[test]
fn test_the_first_mockup_runs_before_the_phase_it_used_to_follow() {
    use loop_modes_e2e::{LoopModeTest, Seam};

    // Recorded rather than printed, so a host without the agent shows up in
    // `just test-results` instead of passing silently.
    if let Some(unavailable) = loop_modes_e2e::unavailable_for("claude", Seam::SessionEdit) {
        ci_skip_tracker::record_skipped_test(
            "plan_implement_e2e::test_the_first_mockup_runs_before_the_phase_it_used_to_follow",
            &unavailable.reason(),
        );
        return;
    }
    const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);
    let scenario =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scenarios/design-first-mockup.yaml");
    let t = LoopModeTest::with_scenario_path("claude", &scenario).expect("prepare the campaign");

    let (mut run, stdout_path, stderr_path) = t
        .spawn_ah_with_env(
            &[
                "exec",
                "design-first",
                "--agent",
                "claude",
                "--facets",
                "market",
                "--facets",
                "technical",
                "--project-name",
                "habits",
                "--poll-ms",
                "250",
                "A habit tracker people actually keep using",
            ],
            &[],
        )
        .expect("start the campaign");
    let output = || {
        format!(
            "--- ah stdout ---\n{}\n--- ah stderr ---\n{}\n--- prompts seen ---\n{}",
            std::fs::read_to_string(&stdout_path).unwrap_or_default(),
            std::fs::read_to_string(&stderr_path).unwrap_or_default(),
            t.prompt_trace()
        )
    };

    let task_id = wait_for(
        "the campaign's workflow task",
        TIMEOUT,
        || t.try_workflow_tasks().ok()?.first().map(|task| task.id.clone()),
        output,
    );
    let request_for = |phase: &str| {
        let (_, list) = t.rest_get(&format!("/tasks/{task_id}/feedback")).ok()?;
        list["items"]
            .as_array()?
            .iter()
            .find(|item| item["context"]["phase"] == phase)
            .cloned()
    };
    let respond = |request: &serde_json::Value, selected: &[&str]| {
        let (code, body) = t
            .rest_post(
                &format!(
                    "/tasks/{task_id}/feedback/{}/respond",
                    request["id"].as_str().unwrap()
                ),
                serde_json::json!({ "response": { "selectedOptions": selected } }),
            )
            .expect("answer a campaign question");
        assert_eq!(code, 200, "answering {}: {body:#}", request["question"]);
    };

    // The user is asked about the mockup, and confirms it.
    let mockup_request = wait_for(
        "the mockup question",
        TIMEOUT,
        || request_for("mockup"),
        output,
    );
    assert_eq!(
        mockup_request["attachments"][0]["type"], "url",
        "the first mockup is put to the user as rendered HTML: {mockup_request:#}"
    );
    respond(&mockup_request, &["as-shown"]);
    // Then the features are put to the user for prioritization.
    let priorities = wait_for(
        "the Phase 4 prioritization question",
        TIMEOUT,
        || request_for("prioritization"),
        output,
    );
    let first_feature =
        priorities["options"][0]["id"].as_str().expect("a feature option").to_string();
    respond(&priorities, &[first_feature.as_str()]);

    let deadline = std::time::Instant::now() + TIMEOUT;
    let status = loop {
        if let Some(status) = run.try_wait().expect("poll the campaign") {
            break status;
        }
        if std::time::Instant::now() >= deadline {
            let _ = run.kill();
            panic!("the campaign did not finish\n{}", output());
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    };
    assert!(status.success(), "the campaign failed\n{}", output());

    // --- The order, read off the daemon. --------------------------------------
    let (_, listing) = t.rest_get(&format!("/tasks/{task_id}/sessions")).expect("list sessions");
    let phase_of = |session: &serde_json::Value| -> String {
        let metadata: serde_json::Value = session["labels"]["sdk.metadata"]
            .as_str()
            .and_then(|raw| serde_json::from_str(raw).ok())
            .unwrap_or_default();
        metadata["phase"].as_str().unwrap_or_default().to_string()
    };
    let rows: Vec<(String, serde_json::Value)> = listing["sessions"]
        .as_array()
        .expect("the task's sessions")
        .iter()
        .map(|session| {
            let id = session["id"].as_str().expect("session id");
            let (code, row) = t.rest_get(&format!("/sessions/{id}")).expect("read a session");
            assert_eq!(code, 200, "{row:#}");
            (phase_of(session), row)
        })
        .collect();
    let in_phase = |phase: &str| -> Vec<&serde_json::Value> {
        rows.iter().filter(|(p, _)| p == phase).map(|(_, row)| row).collect()
    };
    let research = in_phase("research");
    let mockup = in_phase("mockup");
    let plan = in_phase("plan");
    assert_eq!(
        research.len(),
        2,
        "one research session per facet\n{rows:#?}"
    );
    assert_eq!(
        mockup.len(),
        1,
        "exactly one first-mockup session\n{rows:#?}"
    );
    assert_eq!(plan.len(), 1, "exactly one planning session\n{rows:#?}");

    // Concurrently with Phase 1: the mockup's agent was talking to the model
    // before the last research request, and research was talking before the
    // mockup's last request — the turns interleaved. Read off the order in
    // which the mocked provider RECEIVED the requests, a monotonic sequence of
    // what the agents actually did, rather than off session timestamps: a
    // session's `ended_at` is written when the executor reaps it, measurably
    // after the loop already saw the turn end, so a mockup launched only once
    // research had ended (the old order) can still carry a start stamp earlier
    // than research's end stamp. In the request log the old order puts every
    // mockup request after every research request, and fails this.
    let requests = t.upstream_requests();
    let positions = |marker: &str| -> Vec<usize> {
        requests
            .iter()
            .enumerate()
            .filter(|(_, request)| request.user_texts().iter().any(|text| text.contains(marker)))
            .map(|(index, _)| index)
            .collect()
    };
    let research_at = positions("You are running Phase 1 feature discovery");
    let mockup_at = positions("You are producing the first mockup");
    assert!(
        !research_at.is_empty() && !mockup_at.is_empty(),
        "the provider saw no research ({research_at:?}) or no mockup ({mockup_at:?}) request\n{}",
        output()
    );
    let (first_research, last_research) = (research_at[0], research_at[research_at.len() - 1]);
    let (first_mockup, last_mockup) = (mockup_at[0], mockup_at[mockup_at.len() - 1]);
    assert!(
        first_mockup < last_research && first_research < last_mockup,
        "the first mockup must run concurrently with Phase 1 research, not after it: the \
         provider received research requests at {research_at:?} and mockup requests at \
         {mockup_at:?} of {} in total",
        requests.len()
    );

    // Ahead of Phase 4: the mockup question was raised before the
    // prioritization question.
    let mockup_asked = instant(&mockup_request["createdAt"], "the mockup question");
    let priorities_asked = instant(&priorities["createdAt"], "the prioritization question");
    assert!(
        mockup_asked < priorities_asked,
        "the mockup question ({mockup_asked}) must precede Phase 4 ({priorities_asked})"
    );

    // Phase 5 came after both answers, and kept the later mockups.
    let plan_started = instant(&plan[0]["started_at"], "the planning session's start");
    assert!(
        plan_started > priorities_asked,
        "planning ({plan_started}) ran before the user was asked to prioritize ({priorities_asked}): \
         {:#}",
        plan[0]
    );
    let plan_text =
        std::fs::read_to_string(t.workspace().join("specs/habits/habits.milestones.org"))
            .expect("the campaign's plan");
    assert!(
        plan_text.contains("Stand up Storybook; its first story is the agreed mockup"),
        "the accepted plan must stand up the durable design workspace:\n{plan_text}"
    );
    let plan_prompts: Vec<String> = t
        .agent_prompts()
        .into_iter()
        .filter(|prompt| prompt.contains("You are running Phase 5 milestone planning"))
        .collect();
    // Counted as present rather than as exactly one: the agent may open the
    // same conversation more than once on the wire (a retried stream), and
    // every opening carries the same prompt.
    assert!(
        !plan_prompts.is_empty(),
        "no planning prompt reached the provider\n{}",
        output()
    );
    for prompt in &plan_prompts {
        assert!(
            prompt.contains("Storybook")
                && prompt.contains("whose first stories reproduce the agreed mockup")
                && prompt.contains("mockups/habits/index.html"),
            "the planning prompt must ask for the design workspace built from the agreed \
             mockup:\n{prompt}"
        );
    }

    t.assert_only_the_named_agent_spoke();
}
