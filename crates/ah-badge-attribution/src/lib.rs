// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Harbor session attribution for public telemetry badges.
//!
//! Implements the executor side of `specs/Public-Telemetry-Badges.md`
//! § "Session-Level Git & PR Attribution in `.ahr` Recordings": deciding which
//! commits and pull/merge requests a session produced, and building the
//! `SessionGitCommitAttributed`, `SessionPullRequestAttributed` and
//! `SessionRepoInventorySample` session events that record them in the
//! session's `events.ahr`.
//!
//! The two producers share this crate so they attribute identically:
//!
//! - `session_git` (`crates/ah-rest-server/src/session_git.rs`), at session
//!   finalization, attributes the commits of each workspace repository's
//!   `start..end` range ([`git::range_commits`]) and samples its tracked size
//!   ([`git::inventory`]);
//! - the command-trace observer (`crates/ah-command-trace-server`), while the
//!   session runs, attributes the commits a traced `git commit|merge|…`
//!   created ([`git::commits_created_since`]) and the requests a traced
//!   `gh pr …` / `glab mr …` acted on ([`forge`]).
//!
//! `session_git` also checks, at finalization, which of the session owner's
//! open requests each workspace repository's default branch shows merged
//! ([`merge`]), and records a `SessionPullRequestMergeObserved` event for
//! each.
//!
//! A third producer, `ah ask --deep-research`, identifies the briefs it
//! produced through [`research`] and hands them to the session's recorder.
//!
//! **Privacy.** A repository is identified only by its blinded fingerprint
//! ([`identity`]); the events built here carry object ids, timestamps,
//! counts and private digests, never a repository name, URL, path, branch,
//! author or message.

#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used)]

pub mod forge;
pub mod git;
pub mod identity;
pub mod merge;
pub mod paths;
pub mod research;

use ah_rest_api_contract::{
    BadgeForgeKind, BadgePullRequestState, SessionEvent, SessionGitCommitAttributedEvent,
    SessionGitCommitMessageDigestEvent, SessionGitCommitPatchIdEvent,
    SessionPullRequestAttributedEvent, SessionPullRequestBaseBranchEvent,
    SessionRepoInventorySampleEvent,
};
use std::path::Path;

pub use git::{CommitStats, GitError, Inventory};
pub use identity::{
    RepoIdentity, canonical_commit_message, canonicalize_remote, commit_message_digest,
    is_fingerprint, is_object_id, patch_id_digest,
};
pub use merge::{
    BranchTipSource, MergeCandidate, MergeGit, PatchIdCache, RemoteModelTips, deciding_commit,
    judge_candidate, merge_evidence, merge_evidence_in, merge_observations,
    session_less_observation,
};

/// The `git log` options (after `log`, before the commit ids and a closing
/// `--`) that print each named commit's patch as `git diff-tree -p -r -M
/// --root` prints it, for `git patch-id --stable` to read
/// (`ah_repository_fetcher::MirrorReader::patch_ids`, which adds
/// `--no-ext-diff --no-textconv --no-color`). The porcelain `log` reads the
/// user's diff settings that the plumbing `diff-tree` ignores
/// (`diff.noprefix`, `diff.relative`, `diff.algorithm`, `diff.context`,
/// `diff.interHunkContext`;
/// <https://git-scm.com/docs/git-config#Documentation/git-config.txt-diffalgorithm>),
/// so each is named at its default here and no user setting changes the
/// patch and its id. One list for every reader of a mirror's patch ids: the
/// periodic merge detector and the VCS activity metrics
/// (`specs/VCS-Activity-Metrics.md` § "Deduplication") must compute the same
/// id for the same commit. `--no-show-signature` keeps a user's
/// `log.showSignature = true` from running a signature program (`gpg`,
/// `ssh-keygen`) on every signed commit read: the daemon verifies nothing
/// (`specs/VCS-Activity-Metrics.md` § "Features").
pub const MIRROR_PATCH_LOG_OPTIONS: [&str; 14] = [
    "--no-walk=unsorted",
    "--no-show-signature",
    "--format=%H",
    "--src-prefix=a/",
    "--dst-prefix=b/",
    "--no-relative",
    "--diff-algorithm=myers",
    "--unified=3",
    "--inter-hunk-context=0",
    "--ignore-submodules=all",
    "-r",
    "-M",
    "--root",
    "-p",
];

/// The blinded identities one repository's events carry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoFingerprints {
    /// `repo_fingerprint` (64 hex chars).
    pub repo: String,
    /// `project_fingerprint` (64 hex chars).
    pub project: String,
}

impl RepoFingerprints {
    /// The fingerprints of `repository`, in the project whose root is
    /// `project_root`.
    ///
    /// The project is the session's workspace: when the workspace root is
    /// itself a Git repository with an identity, the project's identity is
    /// that repository's; otherwise each repository is its own project. So
    /// every member of a multi-repository workspace shares one project
    /// fingerprint, and a session in a plain checkout has project and repo
    /// fingerprints derived from the same identity under different domains.
    /// `None` when the repository has no identity (no network remote and no
    /// commit).
    pub fn of(repository: &Path, project_root: Option<&Path>) -> Option<Self> {
        let identity = git::repository_identity(repository)?;
        let project = project_root
            .filter(|root| root.join(".git").exists())
            .and_then(git::repository_identity)
            .unwrap_or_else(|| identity.clone());
        Some(Self {
            repo: identity.repo_fingerprint(),
            project: project.project_fingerprint(),
        })
    }
}

/// The current Unix time in seconds (0 before the epoch).
pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// A `SessionGitCommitAttributed` event for one attributed commit.
pub fn commit_event(
    session_id: &str,
    fingerprints: &RepoFingerprints,
    commit: &CommitStats,
    timestamp: u64,
) -> SessionEvent {
    SessionEvent::SessionGitCommitAttributed(SessionGitCommitAttributedEvent {
        session_id: session_id.as_bytes().to_vec(),
        repo_fingerprint: fingerprints.repo.as_bytes().to_vec(),
        project_fingerprint: fingerprints.project.as_bytes().to_vec(),
        commit_sha: commit.sha.as_bytes().to_vec(),
        parent_shas: commit.parents.iter().map(|p| p.as_bytes().to_vec()).collect(),
        authored_at: commit.authored_at.as_bytes().to_vec(),
        lines_added: commit.lines_added,
        lines_removed: commit.lines_removed,
        doc_lines_delta: commit.doc_lines_delta,
        timestamp,
    })
}

/// The `SessionGitCommitPatchId` event that refines [`commit_event`]'s event
/// with the commit's blinded patch id; `None` for a commit without a patch (a
/// merge, an empty commit).
pub fn commit_patch_id_event(
    session_id: &str,
    fingerprints: &RepoFingerprints,
    commit: &CommitStats,
    timestamp: u64,
) -> Option<SessionEvent> {
    let patch_id = commit.patch_id_sha256.as_deref()?;
    Some(SessionEvent::SessionGitCommitPatchId(
        SessionGitCommitPatchIdEvent {
            session_id: session_id.as_bytes().to_vec(),
            repo_fingerprint: fingerprints.repo.as_bytes().to_vec(),
            commit_sha: commit.sha.as_bytes().to_vec(),
            patch_id_sha256: patch_id.as_bytes().to_vec(),
            timestamp,
        },
    ))
}

/// The `SessionGitCommitMessageDigest` event that refines [`commit_event`]'s
/// event with the private digest of the commit's message; `None` for a
/// commit with an empty message.
pub fn commit_message_digest_event(
    session_id: &str,
    fingerprints: &RepoFingerprints,
    commit: &CommitStats,
    timestamp: u64,
) -> Option<SessionEvent> {
    let digest = commit.message_digest_sha256.as_deref()?;
    Some(SessionEvent::SessionGitCommitMessageDigest(
        SessionGitCommitMessageDigestEvent {
            session_id: session_id.as_bytes().to_vec(),
            repo_fingerprint: fingerprints.repo.as_bytes().to_vec(),
            commit_sha: commit.sha.as_bytes().to_vec(),
            message_digest_sha256: digest.as_bytes().to_vec(),
            timestamp,
        },
    ))
}

/// The events that attribute one commit, in the order producers emit them:
/// the commit, then its patch id when it has one, then its message digest
/// when its message is not empty. Separate events because the commit event
/// keeps the layout older builds decode (`specs/Live-Upgrades.md`
/// LU-AREQ7).
pub fn commit_events(
    session_id: &str,
    fingerprints: &RepoFingerprints,
    commit: &CommitStats,
    timestamp: u64,
) -> Vec<SessionEvent> {
    std::iter::once(commit_event(session_id, fingerprints, commit, timestamp))
        .chain(commit_patch_id_event(
            session_id,
            fingerprints,
            commit,
            timestamp,
        ))
        .chain(commit_message_digest_event(
            session_id,
            fingerprints,
            commit,
            timestamp,
        ))
        .collect()
}

/// A `SessionRepoInventorySample` event.
pub fn inventory_event(
    session_id: &str,
    repo_fingerprint: &str,
    inventory: &Inventory,
    timestamp: u64,
) -> SessionEvent {
    SessionEvent::SessionRepoInventorySample(SessionRepoInventorySampleEvent {
        session_id: session_id.as_bytes().to_vec(),
        repo_fingerprint: repo_fingerprint.as_bytes().to_vec(),
        tracked_code_loc: inventory.code_loc,
        tracked_doc_loc: inventory.doc_loc,
        tracked_test_count: inventory.test_count,
        timestamp,
    })
}

/// One pull/merge request a session acted on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequestAttribution {
    /// The request's repository fingerprint.
    pub repo_fingerprint: String,
    /// Its forge.
    pub forge_kind: BadgeForgeKind,
    /// Its number.
    pub number: u64,
    /// The head commit when known, else empty.
    pub head_sha: String,
    /// What the session did.
    pub state: BadgePullRequestState,
}

/// A `SessionPullRequestAttributed` event.
pub fn pull_request_event(
    session_id: &str,
    request: &PullRequestAttribution,
    timestamp: u64,
) -> SessionEvent {
    let observed_at = i64::try_from(timestamp)
        .ok()
        .and_then(|secs| chrono::DateTime::from_timestamp(secs, 0))
        .map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        .unwrap_or_default();
    SessionEvent::SessionPullRequestAttributed(SessionPullRequestAttributedEvent {
        session_id: session_id.as_bytes().to_vec(),
        repo_fingerprint: request.repo_fingerprint.as_bytes().to_vec(),
        forge_kind: request.forge_kind,
        pr_number: request.number,
        head_sha: request.head_sha.as_bytes().to_vec(),
        state: request.state,
        observed_at: observed_at.into_bytes(),
        timestamp,
    })
}

/// A `SessionPullRequestBaseBranch` event: the base (target) branch the
/// command that produced `request`'s event named for it
/// (`specs/Public-Telemetry-Badges.md` § "Merges observed in Git", "Target
/// branch"), emitted right after that request event. `None` for a name that
/// is not a [plain ref name](ah_rest_api_contract::is_plain_ref_name): such a
/// base is never recorded, and the request's merge is then decided by the
/// default branch.
pub fn pull_request_base_branch_event(
    session_id: &str,
    request: &PullRequestAttribution,
    base_branch: &str,
    timestamp: u64,
) -> Option<SessionEvent> {
    ah_rest_api_contract::is_plain_ref_name(base_branch).then(|| {
        SessionEvent::SessionPullRequestBaseBranch(SessionPullRequestBaseBranchEvent {
            session_id: session_id.as_bytes().to_vec(),
            repo_fingerprint: request.repo_fingerprint.as_bytes().to_vec(),
            forge_kind: request.forge_kind,
            pr_number: request.number,
            base_branch: base_branch.as_bytes().to_vec(),
            timestamp,
        })
    })
}

/// What a session's start recorded about one repository, from which its
/// finalization attributes the session's commits.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RangeBaseline<'a> {
    /// `HEAD` at launch; `None` for a repository whose branch was unborn.
    pub start_head: Option<&'a str>,
    /// Every commit a ref pointed at, at launch ([`git::ref_tips`]).
    pub start_tips: &'a [String],
    /// The session's start, Unix seconds; commits committed earlier are
    /// never the session's.
    pub started_at: Option<i64>,
}

/// Attribute the commits of one repository's `start..end` range and sample
/// its tracked size at `end_tree`: the events `session_git` records when a
/// session is finalized.
///
/// `baseline` is `None` for a repository that appeared during the session
/// (a clone, a nested checkout): its history did not start with the session,
/// so no commit is attributed from its range — only commits the
/// command-trace observer saw a session process create are. Its inventory is
/// still sampled.
pub fn finalize_repository(
    session_id: &str,
    repository: &Path,
    project_root: Option<&Path>,
    baseline: Option<&RangeBaseline<'_>>,
    end_head: Option<&str>,
    end_tree: Option<&str>,
    timestamp: u64,
) -> Result<Vec<SessionEvent>, GitError> {
    let Some(fingerprints) = RepoFingerprints::of(repository, project_root) else {
        return Ok(Vec::new());
    };
    let mut events = Vec::new();
    if let (Some(baseline), Some(end_head)) = (baseline, end_head) {
        let mut exclude: Vec<String> = baseline.start_tips.to_vec();
        exclude.extend(baseline.start_head.map(str::to_string));
        for commit in git::range_commits(repository, end_head, &exclude, baseline.started_at)? {
            events.extend(commit_events(session_id, &fingerprints, &commit, timestamp));
        }
    }
    if let Some(tree) = end_tree {
        let inventory = git::inventory(repository, tree)?;
        events.push(inventory_event(
            session_id,
            &fingerprints.repo,
            &inventory,
            timestamp,
        ));
    }
    Ok(events)
}
