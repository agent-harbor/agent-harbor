// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for `ah milestone complete` — the check-then-close gate.
//!
//! Covers M2 verification criterion `milestone_complete_gate_blocks_on_failures`:
//!   - Refuses (non-zero, no status change) when deliverables are unchecked.
//!   - Refuses (non-zero, no status change) when verification criteria are not passing.
//!   - Succeeds and flips `:status:` to `completed` when all gates pass.
//!   - Wiki writeback targets the correct detail page, not the root index file.

use ah_process_output::ReliableOutput;
use std::path::PathBuf;
use std::process::Command;

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

/// Read the raw `:status:` value for a milestone ID from a file by scanning
/// for the heading line and returning the first `:status:` line found below it.
fn status_of(path: &std::path::Path, id: &str) -> String {
    let content = std::fs::read_to_string(path).unwrap();
    let mut lines = content.lines();
    while let Some(line) = lines.next() {
        let trimmed = line.trim_start();
        if trimmed.starts_with('*') {
            if let Some((hid, _)) = trimmed.trim_start_matches('*').trim_start().split_once(':') {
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

// ---------------------------------------------------------------------------
// Single-file layout — gate rejection tests
// ---------------------------------------------------------------------------

const UNCHECKED_DELIVERABLE_FIXTURE: &str = r#"#+TITLE: Gate Test — Unchecked Deliverable

* Document
  :PROPERTIES:
  :next_steps: close M1
  :last_updated: 2026-07-03
  :current_milestone: M1
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: test unchecked deliverable rejection
  :related_specs:
  :END:

  Gate-rejection fixture.

* Milestones

** M1: Unchecked Work
   :PROPERTIES:
   :status: planned
   :complexity: medium
   :END:

*** Deliverables
    - [x] First step done
    - [ ] Second step not done

*** Verification
    - test_name: test_ready
      description: Everything works
      status: passing
"#;

const LINT_FAIL_FIXTURE: &str = r#"#+TITLE: Gate Test — Structural Lint Failure

* Document
  :PROPERTIES:
  :next_steps: close M1
  :last_updated: 2026-07-03
  :current_milestone: M1
  :END:

* Milestones

** M1: Broken Structure
   :PROPERTIES:
   :status: planned
   :complexity: medium
   :END:

*** Deliverables
    - [x] Work was attempted

*** Verification
    - test_name: test_broken
      description: Should never reach close
      status: passing
"#;

const FAILING_VERIFICATION_FIXTURE: &str = r#"#+TITLE: Gate Test — Failing Verification

* Document
  :PROPERTIES:
  :next_steps: close M1
  :last_updated: 2026-07-03
  :current_milestone: M1
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: test failing verification rejection
  :related_specs:
  :END:

  Gate-rejection fixture.

* Milestones

** M1: Unverified Work
   :PROPERTIES:
   :status: planned
   :complexity: small
   :END:

*** Deliverables
    - [x] All deliverables checked

*** Verification
    - test_name: test_not_passing
      description: Not yet implemented
      status: pending
"#;

const ALL_GATES_PASS_FIXTURE: &str = r#"#+TITLE: Gate Test — All Gates Pass

* Document
  :PROPERTIES:
  :next_steps: close M1
  :last_updated: 2026-07-03
  :current_milestone: M1
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: test all-pass close
  :related_specs:
  :END:

  All-pass fixture.

* Milestones

** M1: Ready to Close
   :PROPERTIES:
   :status: planned
   :complexity: large
   :END:

*** Deliverables
    - [x] First step complete
    - [x] Second step complete

*** Verification
    - test_name: test_complete
      description: All checks pass
      status: passing

** M2: Not Started
   :PROPERTIES:
   :status: planned
   :complexity: small
   :END:

*** Deliverables
    - [ ] Future work

*** Verification
    - test_name: test_future
      description: Not implemented
      status: pending
"#;

const DONE_ALIAS_PASSES_FIXTURE: &str = r#"#+TITLE: Gate Test — Done Alias Passes

* Document
  :PROPERTIES:
  :next_steps: close M1
  :last_updated: 2026-07-09
  :current_milestone: M1
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: test done verification alias acceptance
  :related_specs:
  :END:

  Done-alias fixture.

* Milestones

** M1: Ready to Close
   :PROPERTIES:
   :status: planned
   :complexity: medium
   :END:

*** Deliverables
    - [x] First step complete

*** Verification
    - test_name: test_complete
      description: Existing suites may record passing evidence as done
      status: done
"#;

/// Gate blocks when an unchecked deliverable is present.
///
/// Non-zero exit, status unchanged.
#[test]
fn milestone_complete_gate_blocks_on_failures() {
    let tmp = tempfile::tempdir().unwrap();

    // ---- Scenario A: structural lint failure ----
    let file_a = tmp.path().join("lint_fail.milestones.org");
    std::fs::write(&file_a, LINT_FAIL_FIXTURE).unwrap();

    let out = Command::new(ah_bin())
        .args(["milestone", "complete", "M1", file_a.to_str().unwrap()])
        .current_dir(tmp.path())
        .reliable_output()
        .unwrap();
    assert!(
        !out.status.success(),
        "gate must refuse M1 with unchecked deliverable; stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        status_of(&file_a, "M1"),
        "planned",
        "M1 status must remain unchanged when lint gate refuses"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("lint") || stderr.contains("structural"),
        "error message should name the failing lint gate; got: {stderr}"
    );

    // ---- Scenario B: unchecked deliverable ----
    let file_b = tmp.path().join("unchecked.milestones.org");
    std::fs::write(&file_b, UNCHECKED_DELIVERABLE_FIXTURE).unwrap();

    let out = Command::new(ah_bin())
        .args(["milestone", "complete", "M1", file_b.to_str().unwrap()])
        .current_dir(tmp.path())
        .reliable_output()
        .unwrap();
    assert!(
        !out.status.success(),
        "gate must refuse M1 with unchecked deliverable; stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        status_of(&file_b, "M1"),
        "planned",
        "M1 status must remain unchanged when gate refuses"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("unchecked") || stderr.contains("deliverable"),
        "error message should name the failing gate; got: {stderr}"
    );

    // ---- Scenario C: failing/pending verification ----
    let file_c = tmp.path().join("failing_verification.milestones.org");
    std::fs::write(&file_c, FAILING_VERIFICATION_FIXTURE).unwrap();

    let out = Command::new(ah_bin())
        .args(["milestone", "complete", "M1", file_c.to_str().unwrap()])
        .current_dir(tmp.path())
        .reliable_output()
        .unwrap();
    assert!(
        !out.status.success(),
        "gate must refuse M1 with pending verification; stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        status_of(&file_c, "M1"),
        "planned",
        "M1 status must remain unchanged when verification gate refuses"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("verification") || stderr.contains("pending"),
        "error message should name the failing gate; got: {stderr}"
    );

    // ---- Scenario D: all gates pass — flip status to completed ----
    let file_d = tmp.path().join("all_pass.milestones.org");
    std::fs::write(&file_d, ALL_GATES_PASS_FIXTURE).unwrap();

    let out = Command::new(ah_bin())
        .args(["milestone", "complete", "M1", file_d.to_str().unwrap()])
        .current_dir(tmp.path())
        .reliable_output()
        .unwrap();
    assert!(
        out.status.success(),
        "gate must close M1 when all gates pass; stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        status_of(&file_d, "M1"),
        "completed",
        "M1 status must be flipped to completed on success"
    );
    // M2 must be untouched.
    assert_eq!(
        status_of(&file_d, "M2"),
        "planned",
        "M2 must not be affected by closing M1"
    );

    // ---- Scenario E: done alias counts as passing evidence ----
    let file_e = tmp.path().join("done_alias_passes.milestones.org");
    std::fs::write(&file_e, DONE_ALIAS_PASSES_FIXTURE).unwrap();

    let out = Command::new(ah_bin())
        .args(["milestone", "complete", "M1", file_e.to_str().unwrap()])
        .current_dir(tmp.path())
        .reliable_output()
        .unwrap();
    assert!(
        out.status.success(),
        "gate should accept done verification alias; stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        status_of(&file_e, "M1"),
        "completed",
        "M1 status must be flipped when verification evidence is recorded as done"
    );
}

// ---------------------------------------------------------------------------
// Wiki layout — writeback targets the detail page
// ---------------------------------------------------------------------------

/// Wiki root detail page for the wiki writeback test.
const WIKI_DETAIL: &str = r#"#+TITLE: M1: Wiki Ready

* Split Milestone Page

* Milestone Content

** M1: Wiki Ready
   :PROPERTIES:
   :status: planned
   :complexity: medium
   :END:

*** Deliverables
    - [x] Implement the feature

*** Verification
    - test_name: test_wiki_feature
      description: Feature works end to end
      status: passing
"#;

const WIKI_STUB_ROOT: &str = r#"#+TITLE: Wiki Stub Root Test

* Document
  :PROPERTIES:
  :next_steps: close M1
  :last_updated: 2026-07-03
  :current_milestone: M1
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: wiki stub writeback test
  :related_specs:
  :END:

  Wiki stub writeback fixture.

* Milestones

** M1: Wiki Ready
   :PROPERTIES:
   :status: planned
   :milestone_file: milestones/M001-wiki-ready.milestones.org
   :END:
"#;

fn write_wiki_fixture(tmp: &std::path::Path) -> (PathBuf, PathBuf) {
    let milestones_dir = tmp.join("milestones");
    std::fs::create_dir_all(&milestones_dir).unwrap();

    let detail_page = milestones_dir.join("M001-wiki-ready.milestones.org");
    std::fs::write(&detail_page, WIKI_DETAIL).unwrap();

    let root_file = tmp.join("wiki-root.milestones.org");
    std::fs::write(
        &root_file,
        r#"#+TITLE: Wiki Root Test

* Document
  :PROPERTIES:
  :next_steps: close M1
  :last_updated: 2026-07-03
  :current_milestone: M1
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: wiki writeback test
  :related_specs:
  :END:

  Wiki writeback fixture.

* Milestone Index
  | Milestone | Title      | Status  | Page                                                                      |
  |-----------|------------|---------|---------------------------------------------------------------------------|
  | M1        | Wiki Ready | planned | [[file:milestones/M001-wiki-ready.milestones.org][M1: Wiki Ready]] |
"#,
    )
    .unwrap();

    (root_file, detail_page)
}

fn write_wiki_stub_fixture(tmp: &std::path::Path) -> (PathBuf, PathBuf) {
    let milestones_dir = tmp.join("milestones");
    std::fs::create_dir_all(&milestones_dir).unwrap();

    let detail_page = milestones_dir.join("M001-wiki-ready.milestones.org");
    std::fs::write(&detail_page, WIKI_DETAIL).unwrap();

    let root_file = tmp.join("wiki-stub-root.milestones.org");
    std::fs::write(&root_file, WIKI_STUB_ROOT).unwrap();

    (root_file, detail_page)
}

/// Wiki writeback: `ah milestone complete` with a wiki root index writes
/// the updated `:status:` to the detail page, not the root index.
#[test]
fn wiki_writeback_targets_detail_page() {
    let tmp = tempfile::tempdir().unwrap();
    let (root_file, detail_page) = write_wiki_fixture(tmp.path());

    let out = Command::new(ah_bin())
        .args(["milestone", "complete", "M1", root_file.to_str().unwrap()])
        .current_dir(tmp.path())
        .reliable_output()
        .unwrap();
    assert!(
        out.status.success(),
        "wiki complete must close M1 when all gates pass; stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // The detail page must carry the updated status.
    assert_eq!(
        status_of(&detail_page, "M1"),
        "completed",
        "detail page status must be flipped to completed"
    );

    // The root index file must NOT be mutated (it has no M1 heading to rewrite).
    let root_content = std::fs::read_to_string(&root_file).unwrap();
    assert!(
        !root_content.contains(":status: completed"),
        "root index must not be mutated — writeback belongs to the detail page"
    );
}

#[test]
fn wiki_stub_writeback_targets_detail_page() {
    let tmp = tempfile::tempdir().unwrap();
    let (root_file, detail_page) = write_wiki_stub_fixture(tmp.path());

    let out = Command::new(ah_bin())
        .args(["milestone", "complete", "M1", root_file.to_str().unwrap()])
        .current_dir(tmp.path())
        .reliable_output()
        .unwrap();
    assert!(
        out.status.success(),
        "wiki-stub complete must close M1 when all gates pass; stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    assert_eq!(
        status_of(&detail_page, "M1"),
        "completed",
        "detail page status must be flipped to completed"
    );

    assert_eq!(
        status_of(&root_file, "M1"),
        "planned",
        "wiki root stub must keep its own status unchanged"
    );
}
