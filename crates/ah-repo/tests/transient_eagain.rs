// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Repository commands under transient resource exhaustion (agent-harbor
//! #681): `VcsRepo` runs Git inside the long-lived daemon, server and
//! wrapper, and reading Git's stdout and stderr while poll(2) fails with
//! EAGAIN, as it does on a host short of memory, neither panics nor aborts.

#![cfg(target_os = "linux")]

#[path = "../../ah-process-output/tests/support/eagain_shim.rs"]
mod eagain_shim;

use ah_repo::VcsRepo;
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

/// The child's half: a plain command, one read as bytes, and one fed
/// through stdin, each reading Git's stdout and stderr.
#[test]
fn runs_git_under_the_shim() {
    if !eagain_shim::in_child() {
        return;
    }
    let repo = std::env::var("AH_EAGAIN_REPO").expect("the repository");
    let vcs = VcsRepo::new(&repo).expect("the repository");
    assert_eq!(vcs.current_branch().expect("the current branch"), "main");
    assert_eq!(
        vcs.read_file_at_commit("HEAD", "file.txt").expect("file.txt at HEAD"),
        b"one\n"
    );
    vcs.apply_patch("--- a/file.txt\n+++ b/file.txt\n@@ -1 +1 @@\n-one\n+two\n")
        .expect("the patch");
    assert_eq!(
        std::fs::read(Path::new(&repo).join("file.txt")).expect("file.txt"),
        b"two\n"
    );
}

/// The process does not abort (exit 134) when poll(2) fails with EAGAIN
/// while `VcsRepo` reads Git's output.
#[test]
fn a_poll_eagain_while_running_git_does_not_abort() {
    if eagain_shim::in_child() {
        return;
    }
    let dir = tempfile::tempdir().expect("temp dir");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("file.txt"), "one\n").expect("file.txt");
    git(repo, &["add", "file.txt"]);
    git(
        repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-q",
            "-m",
            "one",
        ],
    );

    let status = eagain_shim::run_child(
        "runs_git_under_the_shim",
        // The Rust runtime's own start-up check of stdin, stdout and stderr
        // takes one; the rest are for the repository's commands.
        8,
        0,
        &[
            ("AH_EAGAIN_REPO", repo.to_str().expect("utf-8 path")),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ],
    );
    assert!(
        status.success(),
        "the child failed or aborted under the EAGAIN shim: {status}"
    );
}
