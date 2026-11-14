// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah review` in a checkout whose `.git` Git cannot open is refused before the
//! run exists (`specs/CLI/review.md` § "WHAT A RUN REPORTS ABOUT ITSELF").
//!
//! Review fcf02fda ran four reviewers in workspaces whose `.git ->
//! ../.repo/projects/<repo>.git` dangled: Git silently resolved the enclosing
//! `~/ah/dev` repository, every reviewer answered `pass`, and the run
//! "succeeded". The subject the loop is handed comes from `git rev-parse
//! --show-toplevel`, so a check against it inside the loop can never fire; the
//! refusal has to be made from the checkout itself, before that.

#![cfg(unix)]

use ah_process_output::ReliableOutput;
use std::path::Path;
use std::process::Command;

fn git(root: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .reliable_output()
        .unwrap_or_else(|error| panic!("spawn git {args:?}: {error}"));
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn a_review_in_a_checkout_whose_git_dir_dangles_is_refused_not_run_on_the_enclosing_repository() {
    let fixture = tempfile::tempdir().expect("fixture");
    let outer = fixture.path().join("dev");
    std::fs::create_dir_all(outer.join("x")).expect("create checkout");
    git(&outer, &["init", "-q"]);
    git(&outer, &["config", "user.email", "review@example.invalid"]);
    git(&outer, &["config", "user.name", "Review"]);
    git(&outer, &["config", "commit.gpgsign", "false"]);
    std::fs::write(outer.join("x/reviewed.txt"), "subject\n").expect("write subject");
    git(&outer, &["add", "."]);
    git(&outer, &["commit", "-qm", "enclosing repository"]);
    std::os::unix::fs::symlink("../.repo/projects/x.git", outer.join("x/.git"))
        .expect("dangling .git");
    let home = tempfile::tempdir().expect("AH_HOME");

    // A dry run launches nothing either way; without the refusal it plans a
    // review of the enclosing repository and exits 0.
    let output = Command::new(env!("CARGO_BIN_EXE_ah"))
        .args(["review", "codebase", "--dry-run"])
        .current_dir(outer.join("x"))
        .env("AH_HOME", home.path())
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .reliable_output()
        .expect("run ah review");
    let report = format!(
        "status {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!output.status.success(), "{report}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("not a usable git repository")
            && stderr.contains(&format!(
                "{}",
                outer.join("x").canonicalize().unwrap().display()
            ))
            && stderr.contains("Git discovered"),
        "the refusal names the checkout and Git's reason: {report}"
    );
    // Refused before the run exists: no run directory in either repository.
    for root in [outer.join("x"), outer.clone()] {
        assert!(
            !root.join("target/ah-review").exists(),
            "a run directory was created under {}: {report}",
            root.display()
        );
    }
}

/// `ah review milestone` gates the milestones of the checkout it runs in; a
/// dangling `.git` is refused the same way, not resolved to the enclosing
/// repository's milestones.
#[test]
fn a_milestone_review_in_a_checkout_whose_git_dir_dangles_is_refused() {
    let fixture = tempfile::tempdir().expect("fixture");
    let outer = fixture.path().join("dev");
    std::fs::create_dir_all(outer.join("x")).expect("create checkout");
    git(&outer, &["init", "-q"]);
    std::os::unix::fs::symlink("../.repo/projects/x.git", outer.join("x/.git"))
        .expect("dangling .git");
    let home = tempfile::tempdir().expect("AH_HOME");
    let output = Command::new(env!("CARGO_BIN_EXE_ah"))
        .args(["review", "milestone", "M1"])
        .current_dir(outer.join("x"))
        .env("AH_HOME", home.path())
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .reliable_output()
        .expect("run ah review milestone");
    let report = format!(
        "status {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!output.status.success(), "{report}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("not a usable git repository") && stderr.contains("Git discovered"),
        "the refusal names Git's reason: {report}"
    );
}
