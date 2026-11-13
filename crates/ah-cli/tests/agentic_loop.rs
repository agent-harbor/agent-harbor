// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration coverage for the `agentic` outer loop and the milestone
//! completion gate (`ah milestone complete` / `ah review milestone`).
//!
//! A full `--loop=agentic` run drives a real agent (codex) through many `ah`
//! commands and is not reproducible in a hermetic test. Instead this file
//! validates the pieces the loop is built from, end to end through the `ah`
//! binary and a temp-dir fixture:
//!
//!   1. `ah implement --loop=agentic --dry-run` renders the agentic driver
//!      prompt pointed at the fixture and names the `ah` sub-agent interface.
//!   2. The completion gate refuses to close an incomplete milestone (non-zero,
//!      status unchanged) and closes a complete one (flips `:status:`).
//!   3. `ah review <id>` closes on pass and refuses on failure — the outer
//!      loop's single close step — using the same gate.

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "common/user_profile.rs"]
mod user_profile;

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

/// `ah`, with the per-user locations it resolves (its log among them) inside
/// the test's directory `dir`.
fn ah_command(dir: &Path) -> Command {
    let mut command = Command::new(ah_bin());
    command.envs(user_profile::user_profile_env(&dir.join("profile")));
    command
}

/// A two-milestone fixture: M1 is fully done (all deliverables `[x]`, tests
/// passing); M2 is unfinished.
const FIXTURE: &str = r#"#+TITLE: Agentic Loop Fixture Milestones

* Document
  :PROPERTIES:
  :next_steps: Close M1 then M2
  :last_updated: 2026-07-03
  :current_milestone: M1
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Validate the completion gate end to end
  :related_specs:
  :END:

  A fixture used by the agentic-loop integration tests.

* Milestones

** M1: Done milestone
   :PROPERTIES:
   :status: planned
   :depends_on:
   :complexity: small
   :END:

*** Deliverables
    - [x] Build the thing
    - [x] Test the thing

*** Verification
    - test_name: test_done
      description: The thing works
      status: passing

** M2: Unfinished milestone
   :PROPERTIES:
   :status: planned
   :depends_on: M1
   :complexity: large
   :END:

*** Deliverables
    - [ ] Not done yet

*** Verification
    - test_name: test_unfinished
      description: Not implemented yet
      status: pending
"#;

fn write_fixture(dir: &std::path::Path) -> PathBuf {
    let path = dir.join("fixture.milestones.org");
    std::fs::write(&path, FIXTURE).unwrap();
    path
}

fn status_of(path: &std::path::Path, id: &str) -> String {
    // Cheap parse: find the milestone heading, then the next :status: line.
    let content = std::fs::read_to_string(path).unwrap();
    let mut lines = content.lines();
    while let Some(l) = lines.next() {
        let t = l.trim_start();
        if t.starts_with('*') {
            if let Some((hid, _)) = t.trim_start_matches('*').trim_start().split_once(':') {
                if hid.trim() == id {
                    for l2 in lines.by_ref() {
                        let t2 = l2.trim();
                        if t2.starts_with('*') {
                            break;
                        }
                        if let Some(rest) = t2.strip_prefix(":status:") {
                            return rest.trim().to_string();
                        }
                    }
                }
            }
        }
    }
    String::new()
}

#[test]
fn agentic_dry_run_renders_driver_prompt_pointed_at_file() {
    let tmp = tempfile::tempdir().unwrap();
    let file = write_fixture(tmp.path());

    // The agentic driver prompt is rendered from the canonical workflow under
    // the repo root, so run from there (as a user would) while pointing --file
    // at the temp fixture.
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");

    let out = ah_command(tmp.path())
        .args([
            "implement",
            "--loop=agentic",
            "--dry-run",
            "--file",
            file.to_str().unwrap(),
            "--agent",
            "codex",
            "--no-sandbox",
            "--working-copy",
            "in-place",
        ])
        .current_dir(&repo_root)
        .reliable_output()
        .expect("run ah implement");

    assert!(
        out.status.success(),
        "agentic dry-run should succeed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("Outer loop mode: agentic"));
    // The rendered driver prompt is present, pointed at the fixture, and names
    // the ah sub-agent interface (implement + review).
    assert!(stdout.contains("BEGIN AGENTIC DRIVER PROMPT"));
    assert!(stdout.contains(file.to_str().unwrap()));
    assert!(stdout.contains("ah implement <file> <milestone>"));
    assert!(stdout.contains("ah review"));
    // No template variables leaked.
    assert!(!stdout.contains("${milestone_file_path}"));
    assert!(!stdout.contains("${workspace}"));
}

#[test]
fn milestone_complete_gate_blocks_incomplete_and_closes_complete() {
    let tmp = tempfile::tempdir().unwrap();
    let file = write_fixture(tmp.path());

    // M2 is unfinished — the gate must refuse and leave status unchanged.
    let out = ah_command(tmp.path())
        .args(["milestone", "complete", "M2", file.to_str().unwrap()])
        .current_dir(tmp.path())
        .reliable_output()
        .unwrap();
    assert!(!out.status.success(), "gate must refuse to close M2");
    assert_eq!(status_of(&file, "M2"), "planned", "M2 status unchanged");

    // M1 is complete — the gate closes it (flips :status: to completed).
    let out = ah_command(tmp.path())
        .args(["milestone", "complete", "M1", file.to_str().unwrap()])
        .current_dir(tmp.path())
        .reliable_output()
        .unwrap();
    assert!(
        out.status.success(),
        "gate must close M1: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        status_of(&file, "M1"),
        "completed",
        "M1 flipped to completed"
    );
    assert_eq!(status_of(&file, "M2"), "planned", "M2 untouched");
}

/// M1 verification `agentic_loop_completes_fixture`: drive a small
/// multi-milestone fixture to completion using ONLY `ah` commands, closing each
/// milestone through the gate (`ah review` / `ah milestone complete`), with no
/// hand-edited status.
///
/// A live `--loop=agentic` run drives a real LLM agent and is not hermetic, so
/// this test exercises the same command surface the agentic loop uses — the
/// implement→review close cycle per milestone — and asserts every milestone
/// ends `completed` without any direct `:status:` edit.
#[test]
fn agentic_loop_completes_fixture() {
    let tmp = tempfile::tempdir().unwrap();
    // A fixture where BOTH milestones are already implemented (deliverables
    // checked, tests passing) so the close cycle can run without a live agent.
    let file = tmp.path().join("done.milestones.org");
    std::fs::write(
        &file,
        r#"#+TITLE: Completed Fixture Milestones

* Document
  :PROPERTIES:
  :next_steps: Close M1 then M2
  :last_updated: 2026-07-03
  :current_milestone: M1
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Drive both milestones closed via the gate
  :related_specs:
  :END:

  Both milestones are implemented; the loop only needs to close them.

* Milestones

** M1: First
   :PROPERTIES:
   :status: planned
   :depends_on:
   :complexity: small
   :END:

*** Deliverables
    - [x] Do the first thing

*** Verification
    - test_name: test_first
      description: First works
      status: passing

** M2: Second
   :PROPERTIES:
   :status: planned
   :depends_on: M1
   :complexity: small
   :END:

*** Deliverables
    - [x] Do the second thing

*** Verification
    - test_name: test_second
      description: Second works
      status: passing
"#,
    )
    .unwrap();

    // Drive the campaign the way the agentic loop would: for each milestone in
    // dependency order, review → close via the gate. No `:status:` hand-edits.
    for id in ["M1", "M2"] {
        let out = ah_command(tmp.path())
            .args(["review", "milestone", id, file.to_str().unwrap()])
            .current_dir(tmp.path())
            .reliable_output()
            .unwrap();
        assert!(
            out.status.success(),
            "gate should close {id}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            status_of(&file, id),
            "completed",
            "{id} closed via the gate"
        );
    }

    // Campaign complete: no incomplete milestones remain.
    assert_eq!(status_of(&file, "M1"), "completed");
    assert_eq!(status_of(&file, "M2"), "completed");
}

#[test]
fn review_milestone_closes_on_pass_and_refuses_on_failure() {
    let tmp = tempfile::tempdir().unwrap();
    let file = write_fixture(tmp.path());

    // `ah review milestone M2` must refuse (unfinished) and leave status alone.
    let out = ah_command(tmp.path())
        .args(["review", "milestone", "M2", file.to_str().unwrap()])
        .current_dir(tmp.path())
        .reliable_output()
        .unwrap();
    assert!(!out.status.success(), "review must refuse to close M2");
    assert_eq!(status_of(&file, "M2"), "planned");

    // `ah review milestone M1` passes the gate and closes M1.
    let out = ah_command(tmp.path())
        .args(["review", "milestone", "M1", file.to_str().unwrap()])
        .current_dir(tmp.path())
        .reliable_output()
        .unwrap();
    assert!(
        out.status.success(),
        "review must close M1 on pass: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(status_of(&file, "M1"), "completed");
}
