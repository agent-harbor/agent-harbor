// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The command-trace badge observer against real Git repositories.
//!
//! The trace notifications are the exact protocol messages the shim sends
//! (`ah_command_trace_proto::Request`), built here instead of produced by an
//! injected shim: what is under test is how the observer turns a traced
//! command's start, output and end into attribution, and the shim's own
//! reporting is covered by the command-trace e2e suites. The Git side is
//! real: repositories in a temporary directory, commits made with the system
//! `git`, read back through the observer's job. The forge CLI's output is a
//! recorded `gh` / `glab` transcript line, since no forge may be contacted.

use ah_badge_attribution::{RepoFingerprints, RepoIdentity};
use ah_command_trace_proto::{CommandChunk, CommandEnd, CommandStart, Request};
use ah_command_trace_server::BadgeAttributionObserver;
use ah_process_output::ReliableOutput;
use ah_rest_api_contract::{BadgeForgeKind, BadgePullRequestState, SessionEvent};
use std::path::Path;
use std::process::Command;

const NS: u64 = 1_000_000_000;

fn git_at(repo: &Path, at: u64, args: &[&str]) -> String {
    let date = format!("@{at} +0000");
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "-c",
            "user.name=Agent",
            "-c",
            "user.email=agent@example.invalid",
        ])
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_DATE", &date)
        .reliable_output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn commit(repo: &Path, at: u64, file: &str) -> String {
    std::fs::write(repo.join(file), format!("{file}\n")).expect("write");
    git_at(repo, at, &["add", "-A"]);
    git_at(repo, at, &["commit", "-q", "-m", "secret message"]);
    git_at(repo, at, &["rev-parse", "HEAD"])
}

fn start(id: u64, cwd: &Path, argv: &[&str], at: u64) -> Request {
    Request::CommandStart(CommandStart {
        command_id: id,
        pid: u32::try_from(id).unwrap_or(1),
        ppid: 1,
        cwd: cwd.to_string_lossy().as_bytes().to_vec(),
        executable: argv[0].as_bytes().to_vec(),
        args: argv.iter().map(|a| a.as_bytes().to_vec()).collect(),
        env: Vec::new(),
        start_time_ns: at * NS,
    })
}

fn chunk(id: u64, stream_type: u8, data: &str) -> Request {
    Request::CommandChunk(CommandChunk {
        command_id: id,
        stream_type,
        sequence_no: 0,
        data: data.as_bytes().to_vec(),
        pty_offset: None,
        timestamp_ns: 0,
    })
}

fn end(id: u64, exit_code: u32, at: u64) -> Request {
    Request::CommandEnd(CommandEnd {
        command_id: id,
        exit_code,
        signal: 0,
        end_time_ns: at * NS,
    })
}

#[test]
fn traced_git_commit_attributes_only_the_commits_it_created() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(repo.join("sub")).expect("mkdir");
    git_at(&repo, 0, &["init", "-q"]);
    git_at(
        &repo,
        0,
        &["remote", "add", "origin", "git@github.com:acme/widgets.git"],
    );
    let old = commit(&repo, 1_700_000_000, "old.txt");

    let observer = BadgeAttributionObserver::new("ses-trace", Some(repo.clone()));
    // `git -C .. commit`, run from a subdirectory, at 1_700_000_100.
    let cwd = repo.join("sub");
    assert!(
        observer
            .observe(&start(
                11,
                &cwd,
                &["git", "-C", "..", "commit", "-m", "x"],
                1_700_000_100
            ))
            .is_none()
    );
    let created = commit(&repo, 1_700_000_101, "new.txt");
    let job = observer.observe(&end(11, 0, 1_700_000_102)).expect("job at end");
    let events = job.run();
    // The commit, then its patch id and its message digest, each in an
    // event of its own (LU-AREQ7).
    let [
        SessionEvent::SessionGitCommitAttributed(event),
        SessionEvent::SessionGitCommitPatchId(patch_id),
        SessionEvent::SessionGitCommitMessageDigest(message_digest),
    ] = events.as_slice()
    else {
        panic!("expected a commit event, its patch id and message digest, got {events:?}");
    };
    assert_eq!(patch_id.commit_sha, event.commit_sha);
    assert_eq!(patch_id.patch_id_sha256.len(), 64);
    assert_eq!(message_digest.commit_sha, event.commit_sha);
    assert_eq!(message_digest.repo_fingerprint, event.repo_fingerprint);
    assert_eq!(
        message_digest.message_digest_sha256,
        ah_badge_attribution::commit_message_digest("secret message")
            .expect("a digest")
            .as_bytes()
    );
    assert_eq!(event.session_id, b"ses-trace");
    assert_eq!(String::from_utf8_lossy(&event.commit_sha), created);
    assert_ne!(String::from_utf8_lossy(&event.commit_sha), old);
    assert_eq!(event.lines_added, 1);
    let fingerprints = RepoFingerprints::of(&repo, Some(&repo)).expect("fingerprints");
    assert_eq!(event.repo_fingerprint, fingerprints.repo.as_bytes());
    let json = serde_json::to_string(&events).expect("json");
    for secret in ["widgets", "acme", "secret message", "new.txt"] {
        assert!(!json.contains(secret), "{secret} leaked: {json}");
    }

    // The same commit seen again by an enclosing `git rebase`: not re-emitted.
    assert!(
        observer
            .observe(&start(12, &repo, &["git", "rebase", "main"], 1_700_000_100))
            .is_none()
    );
    let again = observer.observe(&end(12, 0, 1_700_000_103)).expect("job").run();
    assert!(again.is_empty(), "already attributed: {again:?}");

    // A fast-forward-like command that created nothing new.
    assert!(
        observer
            .observe(&start(13, &repo, &["git", "merge", "x"], 1_700_000_200))
            .is_none()
    );
    assert!(observer.observe(&end(13, 0, 1_700_000_201)).expect("job").run().is_empty());
}

#[test]
fn traced_gh_pr_create_and_merge_attribute_the_reported_request() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).expect("mkdir");
    git_at(&repo, 0, &["init", "-q"]);
    git_at(
        &repo,
        0,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/acme/widgets.git",
        ],
    );
    let head = commit(&repo, 1_700_000_000, "a.txt");
    let observer = BadgeAttributionObserver::new("ses-pr", None);

    observer.observe(&start(
        21,
        &repo,
        &["gh", "pr", "create", "--fill"],
        1_700_000_010,
    ));
    observer.observe(&chunk(
        21,
        1,
        "Creating pull request for main into dev in acme/widgets\n",
    ));
    observer.observe(&chunk(21, 0, "https://github.com/acme/widgets/pull/42\n"));
    let created = observer.observe(&end(21, 0, 1_700_000_011)).expect("job").run();
    let SessionEvent::SessionPullRequestAttributed(opened) = created.first().expect("event") else {
        panic!("expected a request event: {created:?}");
    };
    assert_eq!(opened.pr_number, 42);
    assert_eq!(opened.state, BadgePullRequestState::Opened);
    assert_eq!(opened.forge_kind, BadgeForgeKind::Github);
    assert_eq!(
        opened.head_sha,
        head.as_bytes(),
        "created from the current branch"
    );
    let expected = RepoIdentity::Remote("github.com/acme/widgets".into()).repo_fingerprint();
    assert_eq!(opened.repo_fingerprint, expected.as_bytes());
    assert_eq!(
        created.len(),
        1,
        "no base named, no base-branch event: {created:?}"
    );

    // Merged by number: the request repo comes from the checkout's remote;
    // the head is unknown because the command did not act on HEAD's branch.
    observer.observe(&start(
        22,
        &repo,
        &["gh", "pr", "merge", "42", "--squash"],
        1_700_000_020,
    ));
    observer.observe(&chunk(
        22,
        1,
        "✓ Squashed and merged pull request #42 (Fix)\n",
    ));
    let merged = observer.observe(&end(22, 0, 1_700_000_021)).expect("job").run();
    let SessionEvent::SessionPullRequestAttributed(merged) = merged.first().expect("event") else {
        panic!("expected a request event");
    };
    assert_eq!(merged.state, BadgePullRequestState::Merged);
    assert_eq!(merged.pr_number, 42);
    assert!(merged.head_sha.is_empty());
    assert_eq!(merged.repo_fingerprint, expected.as_bytes());

    // A command naming the base records it right after the request event,
    // for the same request; every such command records it again, so the
    // latest one is the request's base.
    for (id, base, at) in [
        (25, "release", 1_700_000_050),
        (26, "main", 1_700_000_060),
        (27, "release", 1_700_000_070),
    ] {
        let line = ["gh", "pr", "edit", "42", "--base", base];
        observer.observe(&start(id, &repo, &line, at));
        observer.observe(&chunk(id, 0, "https://github.com/acme/widgets/pull/42\n"));
        let edited = observer.observe(&end(id, 0, at + 1)).expect("job").run();
        let Some(SessionEvent::SessionPullRequestBaseBranch(recorded)) = edited.last() else {
            panic!("expected a base-branch event last: {edited:?}");
        };
        assert_eq!(recorded.base_branch, base.as_bytes(), "{line:?}");
        assert_eq!(recorded.pr_number, 42);
        assert_eq!(recorded.forge_kind, BadgeForgeKind::Github);
        assert_eq!(recorded.repo_fingerprint, expected.as_bytes());
        assert_eq!(recorded.session_id, b"ses-pr");
        assert_eq!(recorded.timestamp, at + 1);
        if id == 25 {
            assert!(
                matches!(
                    edited.first(),
                    Some(SessionEvent::SessionPullRequestAttributed(e))
                        if e.state == BadgePullRequestState::Updated && e.pr_number == 42
                ),
                "the request event comes first: {edited:?}"
            );
        }
    }
    // An unsafe base is never recorded; the request still is.
    observer.observe(&start(
        28,
        &repo,
        &["gh", "pr", "create", "--base=-x"],
        1_700_000_080,
    ));
    observer.observe(&chunk(28, 0, "https://github.com/acme/widgets/pull/44\n"));
    let unsafe_base = observer.observe(&end(28, 0, 1_700_000_081)).expect("job").run();
    assert!(
        matches!(
            unsafe_base.as_slice(),
            [SessionEvent::SessionPullRequestAttributed(e)] if e.pr_number == 44
        ),
        "{unsafe_base:?}"
    );

    // A failed command and a read-only one attribute nothing.
    observer.observe(&start(23, &repo, &["gh", "pr", "create"], 1_700_000_030));
    observer.observe(&chunk(23, 0, "https://github.com/acme/widgets/pull/43\n"));
    assert!(observer.observe(&end(23, 1, 1_700_000_031)).is_none());
    observer.observe(&start(
        24,
        &repo,
        &["gh", "pr", "view", "42"],
        1_700_000_040,
    ));
    assert!(observer.observe(&end(24, 0, 1_700_000_041)).is_none());
}

#[test]
fn traced_glab_mr_create_in_another_project_uses_the_reported_url() {
    let dir = tempfile::tempdir().expect("tempdir");
    let observer = BadgeAttributionObserver::new("ses-mr", None);
    // Not inside any repository: the URL alone identifies the project.
    observer.observe(&start(
        31,
        dir.path(),
        &["glab", "mr", "create", "-R", "group/sub/project"],
        5,
    ));
    observer.observe(&chunk(
        31,
        0,
        "!7 title\nhttps://gitlab.com/group/sub/project/-/merge_requests/7\n",
    ));
    let events = observer.observe(&end(31, 0, 6)).expect("job").run();
    let SessionEvent::SessionPullRequestAttributed(event) = events.first().expect("event") else {
        panic!("expected a request event");
    };
    assert_eq!(event.forge_kind, BadgeForgeKind::Gitlab);
    assert_eq!(event.pr_number, 7);
    assert!(
        event.head_sha.is_empty(),
        "no checkout of that project here"
    );
    assert_eq!(
        event.repo_fingerprint,
        RepoIdentity::Remote("gitlab.com/group/sub/project".into())
            .repo_fingerprint()
            .as_bytes()
    );
}
