// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! IP-M13 end-to-end CLI validation (offline-smoke).
//!
//! Live IP-M13 verification requires LLM provider credentials so the
//! outer agent + reviewers can run against a real goal in the
//! agent-harbor repository. This test substitutes the `--dry-run`
//! short-circuit on `ah plan` for the live provider lookup, asserting
//! that the CLI:
//!
//!   1. parses `--iteration=auto --dry-run` together with a goal
//!      argument,
//!   2. infers the output milestone-file path under the configured
//!      `--directory` using the IP-M3 kebab-case rule, and
//!   3. exits with code 0 without contacting any provider.
//!
//! The TypeScript-side counterpart at
//! `packages/loop-driver/tests/ip-m13-integration.test.ts` exercises
//! the dispatcher + orchestrator + iteration-log composition. Together
//! they cover the IP-M13 verification surface offline; live
//! verification is documented in
//! `specs/Public/IP-M13-Live-Validation.md`.
//!
//! Invocation:
//!   `AH_TEST_RESOURCE_GUARD=1 cargo nextest run -p ah-cli ip_m13`

use assert_cmd::prelude::*;
use std::process::Command;
use tempfile::TempDir;

/// Get a handle to the `ah` binary built by the workspace.
fn ah_bin() -> Command {
    Command::new(assert_cmd::cargo::cargo_bin!("ah"))
}

/// Expected inferred basename for the fixture goal "Add foo bar baz to
/// the planner backlog". The IP-M3 rule strips the leading "Add" verb,
/// drops the stopwords `to` and `the`, and joins the remaining
/// substantive tokens with hyphens.
const FIXTURE_GOAL: &str = "Add foo bar baz to the planner backlog";
const FIXTURE_EXPECTED_BASENAME: &str = "foo-bar-baz-planner-backlog.milestones.org";

#[test]
fn ip_m13_plan_dry_run_parses_and_infers_path() {
    let tmp = TempDir::new().expect("tempdir");
    let directory = tmp.path().join("specs").join("Public");
    std::fs::create_dir_all(&directory).expect("mkdir -p specs/Public");

    let mut cmd = ah_bin();
    cmd.args(["plan", "--iteration=auto", "--dry-run", "--directory"]);
    cmd.arg(&directory);
    cmd.arg(FIXTURE_GOAL);

    let output = cmd.assert().success().get_output().stdout.clone();
    let stdout = String::from_utf8_lossy(&output);

    // The dry-run path prints the inferred output path. The basename
    // must match the IP-M3 kebab-cased rule for the fixture goal.
    let expected_path = directory.join(FIXTURE_EXPECTED_BASENAME);
    assert!(
        stdout.contains(expected_path.to_str().expect("utf-8 path")),
        "dry-run stdout should contain inferred path '{}', got:\n{}",
        expected_path.display(),
        stdout,
    );

    // The dry-run path mentions the iteration mode it parsed.
    assert!(
        stdout.contains("Auto"),
        "dry-run stdout should mention the parsed iteration mode 'Auto', got:\n{}",
        stdout,
    );
}

#[test]
fn ip_m13_plan_dry_run_default_iteration_mode_is_auto() {
    // Omitting `--iteration` defaults to `auto` per IP-M1 decision D5.
    // The dry-run path surfaces this so the live IP-M13 procedure can
    // omit `--iteration` and still get the loop.
    let tmp = TempDir::new().expect("tempdir");
    let directory = tmp.path().join("specs").join("Public");
    std::fs::create_dir_all(&directory).expect("mkdir -p specs/Public");

    let mut cmd = ah_bin();
    cmd.args(["plan", "--dry-run", "--directory"]);
    cmd.arg(&directory);
    cmd.arg("Implement zero-downtime migrations");

    let output = cmd.assert().success().get_output().stdout.clone();
    let stdout = String::from_utf8_lossy(&output);
    assert!(
        stdout.contains("Auto"),
        "dry-run stdout should report Auto iteration mode by default, got:\n{}",
        stdout,
    );

    // Verb prefix stripped: "Implement" must not appear in the
    // inferred basename.
    let expected_basename = "zero-downtime-migrations.milestones.org";
    let expected_path = directory.join(expected_basename);
    assert!(
        stdout.contains(expected_path.to_str().expect("utf-8 path")),
        "dry-run stdout should infer '{}' for verb-prefixed goal, got:\n{}",
        expected_basename,
        stdout,
    );
}

#[test]
fn ip_m13_plan_dry_run_iteration_one_parses_as_single() {
    // `--iteration=1` is the draft-only / single-pass mode.
    let tmp = TempDir::new().expect("tempdir");
    let directory = tmp.path().join("specs").join("Public");
    std::fs::create_dir_all(&directory).expect("mkdir -p specs/Public");

    let mut cmd = ah_bin();
    cmd.args(["plan", "--iteration=1", "--dry-run", "--directory"]);
    cmd.arg(&directory);
    cmd.arg("Add foo");

    let output = cmd.assert().success().get_output().stdout.clone();
    let stdout = String::from_utf8_lossy(&output);
    assert!(
        stdout.contains("Single"),
        "dry-run stdout should report Single iteration mode for --iteration=1, got:\n{}",
        stdout,
    );
}
