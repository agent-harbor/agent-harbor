// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Public-Telemetry-Badges: the patch id and the message digest
//! [`ah_analytics::ledger_observations`] gives each commit it hands the
//! per-user ledger (`specs/Public-Telemetry-Badges.md` § "Commit & PR
//! Deduplication Ledger").
//!
//! The ledger records a session's own commits and pull requests only: a
//! commit event attributed to another session, or with anything but a
//! lowercase hex digest where a fingerprint (64 characters) or a Git object id
//! (40 or 64) belongs, is dropped, under the same rule the session-tier commit
//! counter applies; so is a pull-request event of another session, of a
//! malformed repository fingerprint or numbered 0. A request's head is kept
//! only when it is a Git object id.
//!
//! A patch id and a message digest travel in events of their own, after the
//! commit event they refine (`specs/Live-Upgrades.md` LU-AREQ7). The ledger
//! deduplicates rebased and cherry-picked commits by them, so a commit must
//! carry exactly its own session's well-formed ones: an event of another
//! session, or one with anything but a lowercase hex digest where a
//! fingerprint, object id, patch id or message digest belongs, gives none,
//! and a commit without such an event has none.
//!
//! Synthetic events only. Each test writes its full output to its own log
//! (`ah_otel::test_support::TestLog`), printed only when it fails.

use ah_analytics::ledger_observations;
use ah_domain_types::telemetry_badge::BadgePullRequestAction;
use ah_otel::test_support::TestLog;
use ah_rest_api_contract::{
    BadgeForgeKind, BadgePullRequestState, SessionEvent, SessionGitCommitAttributedEvent,
    SessionGitCommitMessageDigestEvent, SessionGitCommitPatchIdEvent,
    SessionPullRequestAttributedEvent,
};

const SESSION: &str = "ses-ledger";
const OTHER_SESSION: &str = "ses-other";

/// `len` copies of `digit`: a well-formed lowercase hex digest when `digit`
/// is one.
fn hex(digit: char, len: usize) -> String {
    digit.to_string().repeat(len)
}

fn commit(session: &str, repo: &str, sha: &str, timestamp: u64) -> SessionEvent {
    commit_in_project(session, repo, &hex('b', 64), sha, timestamp)
}

fn commit_in_project(
    session: &str,
    repo: &str,
    project: &str,
    sha: &str,
    timestamp: u64,
) -> SessionEvent {
    SessionEvent::SessionGitCommitAttributed(SessionGitCommitAttributedEvent {
        session_id: session.as_bytes().to_vec(),
        repo_fingerprint: repo.as_bytes().to_vec(),
        project_fingerprint: project.as_bytes().to_vec(),
        commit_sha: sha.as_bytes().to_vec(),
        parent_shas: Vec::new(),
        authored_at: Vec::new(),
        lines_added: 3,
        lines_removed: 1,
        doc_lines_delta: 0,
        timestamp,
    })
}

fn patch_id(session: &str, repo: &str, sha: &str, patch_id: &str) -> SessionEvent {
    SessionEvent::SessionGitCommitPatchId(SessionGitCommitPatchIdEvent {
        session_id: session.as_bytes().to_vec(),
        repo_fingerprint: repo.as_bytes().to_vec(),
        commit_sha: sha.as_bytes().to_vec(),
        patch_id_sha256: patch_id.as_bytes().to_vec(),
        timestamp: 1,
    })
}

fn message_digest(session: &str, repo: &str, sha: &str, digest: &str) -> SessionEvent {
    SessionEvent::SessionGitCommitMessageDigest(SessionGitCommitMessageDigestEvent {
        session_id: session.as_bytes().to_vec(),
        repo_fingerprint: repo.as_bytes().to_vec(),
        commit_sha: sha.as_bytes().to_vec(),
        message_digest_sha256: digest.as_bytes().to_vec(),
        timestamp: 1,
    })
}

fn pull_request(
    session: &str,
    repo: &str,
    number: u64,
    head: &str,
    state: BadgePullRequestState,
    timestamp: u64,
) -> SessionEvent {
    SessionEvent::SessionPullRequestAttributed(SessionPullRequestAttributedEvent {
        session_id: session.as_bytes().to_vec(),
        repo_fingerprint: repo.as_bytes().to_vec(),
        forge_kind: BadgeForgeKind::Github,
        pr_number: number,
        head_sha: head.as_bytes().to_vec(),
        state,
        observed_at: Vec::new(),
        timestamp,
    })
}

/// Three commits of one session in one repository:
///
/// - `own` has its session's patch id and message digest: it carries both;
/// - `foreign` has none of its own, only another session's for the same
///   repository and commit id: it carries none;
/// - `malformed` has its session's events, but with a non-digest patch id
///   and an uppercase message digest: it carries none.
#[test]
fn ledger_commits_carry_only_their_sessions_well_formed_digests() {
    let mut log = TestLog::new("analytics-ledger-commit-digests");
    let repo = hex('a', 64);
    let (own, foreign, malformed) = (hex('1', 40), hex('2', 40), hex('3', 40));
    let (own_patch_id, own_digest) = (hex('c', 64), hex('d', 64));
    let events = [
        commit(SESSION, &repo, &own, 100),
        patch_id(SESSION, &repo, &own, &own_patch_id),
        message_digest(SESSION, &repo, &own, &own_digest),
        commit(SESSION, &repo, &foreign, 110),
        patch_id(OTHER_SESSION, &repo, &foreign, &hex('e', 64)),
        message_digest(OTHER_SESSION, &repo, &foreign, &hex('f', 64)),
        commit(SESSION, &repo, &malformed, 120),
        patch_id(SESSION, &repo, &malformed, "not-a-patch-id"),
        message_digest(SESSION, &repo, &malformed, &hex('D', 64)),
    ];

    let observations = ledger_observations(SESSION, &events);
    log.record("observations", &observations);

    let digests: Vec<(&str, Option<&str>, Option<&str>)> = observations
        .commits
        .iter()
        .map(|commit| {
            (
                commit.commit_sha.as_str(),
                commit.patch_id_sha256.as_deref(),
                commit.message_digest_sha256.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        digests,
        vec![
            (
                own.as_str(),
                Some(own_patch_id.as_str()),
                Some(own_digest.as_str())
            ),
            (foreign.as_str(), None, None),
            (malformed.as_str(), None, None),
        ]
    );
    assert!(
        observations.commits.iter().all(|commit| commit.session_id == SESSION),
        "every observation is the replayed session's"
    );
}

/// Of six commit events of one replay, the ledger records the two that are the
/// session's own and well formed (a 40-character SHA-1 id and a 64-character
/// SHA-256 one), in event order, and drops the one attributed to another
/// session and the three with a 63-character repository fingerprint, an
/// uppercase project fingerprint or a 39-character commit id.
#[test]
fn ledger_records_only_the_sessions_well_formed_commits() {
    let mut log = TestLog::new("analytics-ledger-commit-validation");
    let (repo, project) = (hex('a', 64), hex('b', 64));
    let (sha1_id, sha256_id) = (hex('1', 40), hex('6', 64));
    let events = [
        commit(SESSION, &repo, &sha1_id, 100),
        commit(OTHER_SESSION, &repo, &hex('2', 40), 110),
        commit(SESSION, &hex('a', 63), &hex('3', 40), 120),
        commit_in_project(SESSION, &repo, &hex('B', 64), &hex('4', 40), 130),
        commit(SESSION, &repo, &hex('5', 39), 140),
        commit_in_project(SESSION, &repo, &project, &sha256_id, 150),
    ];

    let observations = ledger_observations(SESSION, &events);
    log.record("observations", &observations);

    let recorded: Vec<(&str, &str, &str, u64)> = observations
        .commits
        .iter()
        .map(|commit| {
            (
                commit.repo_fingerprint.as_str(),
                commit.project_fingerprint.as_str(),
                commit.commit_sha.as_str(),
                commit.observed_at,
            )
        })
        .collect();
    assert_eq!(
        recorded,
        vec![
            (repo.as_str(), project.as_str(), sha1_id.as_str(), 100),
            (repo.as_str(), project.as_str(), sha256_id.as_str(), 150),
        ]
    );
}

/// Of five pull-request events of one replay, the ledger records the two that
/// name a real request of the session's in a well-formed repository: opened at
/// a Git object id, then updated with a head that is none (kept without one).
/// It drops another session's request, a request numbered 0 and one in a
/// repository with a 63-character fingerprint.
#[test]
fn ledger_records_only_the_sessions_real_pull_requests() {
    let mut log = TestLog::new("analytics-ledger-pull-request-validation");
    let (repo, head) = (hex('a', 64), hex('7', 40));
    let opened = BadgePullRequestState::Opened;
    let events = [
        pull_request(SESSION, &repo, 7, &head, opened, 100),
        pull_request(OTHER_SESSION, &repo, 8, &head, opened, 110),
        pull_request(SESSION, &repo, 0, &head, opened, 120),
        pull_request(SESSION, &hex('a', 63), 9, &head, opened, 130),
        pull_request(
            SESSION,
            &repo,
            7,
            "main",
            BadgePullRequestState::Updated,
            140,
        ),
    ];

    let observations = ledger_observations(SESSION, &events);
    log.record("observations", &observations);

    let recorded: Vec<(&str, &str, u64, Option<&str>, BadgePullRequestAction, u64)> = observations
        .pull_requests
        .iter()
        .map(|request| {
            (
                request.repo_fingerprint.as_str(),
                request.forge_kind.as_str(),
                request.pr_number,
                request.head_sha.as_deref(),
                request.action,
                request.observed_at,
            )
        })
        .collect();
    assert_eq!(
        recorded,
        vec![
            (
                repo.as_str(),
                "github",
                7,
                Some(head.as_str()),
                BadgePullRequestAction::Opened,
                100
            ),
            (
                repo.as_str(),
                "github",
                7,
                None,
                BadgePullRequestAction::Updated,
                140
            ),
        ]
    );
    assert!(
        observations.pull_requests.iter().all(|request| request.session_id == SESSION),
        "every observation is the replayed session's"
    );
}
