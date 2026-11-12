// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Git under transient resource exhaustion (agent-harbor #679): reading a
//! Git command's output while poll(2) fails with EAGAIN, as it did when the
//! `ah` wrapper aborted reading a repository's identity for a badge
//! attribution, neither panics nor aborts.

#![cfg(target_os = "linux")]

#[path = "../../ah-process-output/tests/support/eagain_shim.rs"]
mod eagain_shim;

use std::path::Path;
use std::process::Command;

fn git(repo: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .status()
        .expect("git");
    assert!(status.success(), "git {args:?}: {status}");
}

/// The child's half: read the repository the parent made.
#[test]
fn reads_git_under_the_shim() {
    if !eagain_shim::in_child() {
        return;
    }
    let repo = std::env::var("AH_EAGAIN_REPO").expect("the repository");
    let repo = Path::new(&repo);
    let top = ah_badge_attribution::git::toplevel(repo).expect("the toplevel");
    assert_eq!(top.canonicalize().unwrap(), repo.canonicalize().unwrap());
    let identity = ah_badge_attribution::git::repository_identity(repo);
    assert!(identity.is_some(), "the repository's identity");
}

/// The process does not abort (exit 134) when poll(2) fails with EAGAIN
/// while it reads Git's stdout and stderr, and still reads them.
#[test]
fn a_poll_eagain_while_reading_git_does_not_abort() {
    if eagain_shim::in_child() {
        return;
    }
    let dir = tempfile::tempdir().expect("temp dir");
    let repo = dir.path();
    git(repo, &["init", "-q"]);
    git(
        repo,
        &[
            "remote",
            "add",
            "origin",
            "https://example.com/acme/widgets.git",
        ],
    );

    let status = eagain_shim::run_child(
        "reads_git_under_the_shim",
        // The Rust runtime's own start-up check of stdin, stdout and stderr
        // takes one (and falls back without poll); the rest are for Git.
        5,
        0,
        &[("AH_EAGAIN_REPO", repo.to_str().expect("utf-8 path"))],
    );
    assert!(
        status.success(),
        "the child failed or aborted under the EAGAIN shim: {status}"
    );
}
