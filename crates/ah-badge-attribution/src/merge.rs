// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Seeing in Git that a pull/merge request was merged
//! (`specs/Public-Telemetry-Badges.md` § "Session-Level Git & PR Attribution
//! in `.ahr` Recordings", item 5, "Merges observed in Git").
//!
//! At a session's finalization `session_git` hands this module the session
//! owner's still-open requests (each with the latest head the owner's
//! sessions saw on it, and the latest base branch a command of theirs named
//! for it) and each workspace repository. A request is merged when the
//! commit that decides ([`deciding_commit`]: the request's base branch, else
//! the default branch, of the remote the request's repository fingerprint
//! names) contains it, by the first of three checks that holds, with `B` the
//! merge base of the head `H` and that commit `D`:
//!
//! 1. **`ancestor`**: `H` is an ancestor of `D` (a merge commit or a
//!    fast-forward);
//! 2. **`patch_ids`**: every non-merge commit of `B..H` that has a patch has
//!    the patch id of some non-merge commit of `B..D` (a rebase merge; a
//!    partial cherry-pick is not a merge);
//! 3. **`combined_patch_id`**: the patch id of the whole change `B..H` is
//!    that of some non-merge commit of `B..D` (a squash merge).
//!
//! `B..D` is read up to its newest [`MAX_MERGE_CHECK_COMMITS`] non-merge
//! commits, and a request whose `B..H` has more than that is judged by
//! checks 1 and 3 alone. Nothing is fetched: the checks read the
//! remote-tracking refs and objects the checkout already has, so a merge the
//! checkout has not fetched is not seen, and a branch merged only locally
//! never counts (local branches are never read). A head whose object the
//! checkout does not have is not checked.
//!
//! **Trust.** The checkout is the session's, so the remote-tracking refs it
//! reads are what the session left there; the observation can only mark a
//! request the owner's sessions already recorded, at a head they produced or
//! saw (the ledger's rule), and a badge that must show forge-confirmed merges
//! alone sets `require_forge_verified_commits`.
//!
//! **Privacy.** Only blinded fingerprints, object ids and the evidence kind
//! leave this module; remote names, URLs, branch names (the base branch
//! included, which comes in with the candidate) and patch ids are read and
//! dropped.

use crate::git::{self, GitError, MAX_ATTRIBUTED_COMMITS};
use crate::identity::{RepoIdentity, canonicalize_remote, is_object_id};
use ah_rest_api_contract::{
    BadgeForgeKind, BadgeMergeEvidence, SessionEvent, SessionPullRequestMergeObservedEvent,
    is_plain_ref_name,
};
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// The most commits of a merge check's `B..D` (the default branch past the
/// request's merge base) that are read, newest first, and the most commits
/// of `B..H` that check 2 compares. The attribution's bound, for the same
/// reason: a pathological history never stalls finalization.
pub const MAX_MERGE_CHECK_COMMITS: usize = MAX_ATTRIBUTED_COMMITS;

/// A request of the session's owner that no session has seen merged yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeCandidate {
    /// The request's repository fingerprint (64 hex characters).
    pub repo_fingerprint: String,
    /// The request's forge.
    pub forge_kind: BadgeForgeKind,
    /// The request's number.
    pub number: u64,
    /// The latest head the owner's sessions saw on the request.
    pub head_sha: String,
    /// The latest base (target) branch a command of the owner's sessions
    /// named for the request (`gh pr create|edit --base`, `glab mr
    /// create|update --target-branch`); `None` when none did, and then the
    /// default branch decides.
    pub base_branch: Option<String>,
}

/// The commit that decides whether a request of the repository whose
/// fingerprint is `repo_fingerprint` is merged, `None` when this checkout
/// cannot decide it.
///
/// The request's repository is each remote of `repo`, `origin` first and
/// then by name, whose canonical URL gives that fingerprint. Of those:
///
/// 1. when `base_branch` (the request's target branch, recorded from the
///    command that opened or edited it) is known, the commit
///    `refs/remotes/<remote>/<base_branch>` names for the first remote that
///    has that ref: the target branch as the checkout last fetched it;
/// 2. otherwise, and also when the base is known but no such remote-tracking
///    ref exists (the checkout never fetched that branch, or it was deleted
///    after the merge), the commit `refs/remotes/<remote>/HEAD` names for
///    the first remote that has one: the default branch, as before the base
///    was recorded. An absent base ref counts as an unknown base.
///
/// A remote or base whose name is not a [plain ref name](is_plain_ref_name)
/// is never read (a base that is not one counts as unknown), so the only
/// argument `git` receives is a full `refs/…` name of plain components:
/// never an option and never revision syntax. Local branches are never
/// read.
///
/// This is the one place that says which ref decides
/// (`specs/Public-Telemetry-Badges.md` § "Merges observed in Git", "Target
/// branch"): every check is made against the commit it returns.
pub fn deciding_commit(
    repo: &Path,
    repo_fingerprint: &str,
    base_branch: Option<&str>,
) -> Result<Option<String>, GitError> {
    let remotes: Vec<String> = git::remote_urls(repo)
        .into_iter()
        .filter(|(name, url)| {
            is_plain_ref_name(name)
                && canonicalize_remote(url).is_some_and(|canonical| {
                    RepoIdentity::Remote(canonical).repo_fingerprint() == repo_fingerprint
                })
        })
        .map(|(name, _)| name)
        .collect();
    let base_branch = base_branch.filter(|base| is_plain_ref_name(base));
    let branches = base_branch.into_iter().chain(std::iter::once("HEAD"));
    for branch in branches {
        for name in &remotes {
            if let Some(commit) = remote_tracking_commit(repo, name, branch)? {
                return Ok(Some(commit));
            }
        }
    }
    Ok(None)
}

/// The commit `refs/remotes/<remote>/<branch>` names, `None` when the
/// checkout has no such ref. Both names are plain ref names
/// ([`deciding_commit`] checks them), so the argument is a full ref name:
/// never an option and never revision syntax.
fn remote_tracking_commit(
    repo: &Path,
    remote: &str,
    branch: &str,
) -> Result<Option<String>, GitError> {
    let reference = format!("refs/remotes/{remote}/{branch}^{{commit}}");
    let output = git::run(
        repo,
        &["rev-parse", "--verify", "--quiet", &reference],
        None,
    )?;
    let commit = output.stdout.trim();
    Ok((output.status.success() && is_object_id(commit)).then(|| commit.to_string()))
}

/// Whether `repo` has `sha` as a commit object (no lazy fetch: the command
/// environment forbids one).
fn has_commit(repo: &Path, sha: &str) -> Result<bool, GitError> {
    if !is_object_id(sha) {
        return Ok(false);
    }
    let object = format!("{sha}^{{commit}}");
    Ok(git::run(repo, &["cat-file", "-e", &object], None)?.status.success())
}

/// Whether `ancestor` is an ancestor of (or equal to) `descendant`.
fn is_ancestor(repo: &Path, ancestor: &str, descendant: &str) -> Result<bool, GitError> {
    let output = git::run(
        repo,
        &["merge-base", "--is-ancestor", ancestor, descendant],
        None,
    )?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(GitError::Failed {
            command: "merge-base".into(),
            status: output.status.to_string(),
            stderr: output.stderr,
        }),
    }
}

/// The best common ancestor of `a` and `b`, `None` when their histories
/// share none.
fn merge_base(repo: &Path, a: &str, b: &str) -> Result<Option<String>, GitError> {
    let output = git::run(repo, &["merge-base", a, b], None)?;
    let base = output.stdout.lines().next().unwrap_or_default().trim();
    match output.status.code() {
        Some(0) if is_object_id(base) => Ok(Some(base.to_string())),
        Some(1) => Ok(None),
        _ => Err(GitError::Failed {
            command: "merge-base".into(),
            status: output.status.to_string(),
            stderr: output.stderr,
        }),
    }
}

/// The non-merge commits reachable from `tip` and not from `base`, newest
/// first, at most `limit` of them.
fn non_merge_commits(
    repo: &Path,
    tip: &str,
    base: &str,
    limit: usize,
) -> Result<Vec<String>, GitError> {
    let max_count = format!("--max-count={limit}");
    let input = format!("{tip}\n^{base}\n");
    let listing = git::checked(
        repo,
        &["rev-list", "--no-merges", &max_count, "--stdin"],
        Some(input.as_bytes()),
    )?;
    listing
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|sha| {
            if is_object_id(sha) {
                Ok(sha.to_string())
            } else {
                Err(GitError::Parse {
                    command: "rev-list".into(),
                    detail: "commit id".into(),
                })
            }
        })
        .collect()
}

/// The blinded patch ids of commits, computed once per repository however
/// many requests' checks read them (the default branch's commits past each
/// request's merge base largely overlap).
#[derive(Default)]
struct PatchIdCache {
    /// Commit id to its blinded patch id; `None` for a commit with none
    /// (an empty commit).
    ids: HashMap<String, Option<String>>,
}

impl PatchIdCache {
    /// The patch ids of `commits` (those that have one), reading the
    /// commits not read before in one batch.
    fn of(&mut self, repo: &Path, commits: &[String]) -> Result<HashSet<String>, GitError> {
        let missing: Vec<&str> = commits
            .iter()
            .filter(|commit| !self.ids.contains_key(*commit))
            .map(String::as_str)
            .collect();
        if !missing.is_empty() {
            let mut read = git::patch_ids(repo, &missing)?;
            for commit in missing {
                self.ids.insert(commit.to_string(), read.remove(commit));
            }
        }
        Ok(commits
            .iter()
            .filter_map(|commit| self.ids.get(commit).cloned().flatten())
            .collect())
    }
}

/// Whether the commit `decided` contains the request whose head is `head`,
/// and by which check (module documentation). `None` when it does not, or
/// when `repo` lacks either commit.
pub fn merge_evidence(
    repo: &Path,
    head: &str,
    decided: &str,
) -> Result<Option<BadgeMergeEvidence>, GitError> {
    merge_evidence_with(repo, head, decided, &mut PatchIdCache::default())
}

fn merge_evidence_with(
    repo: &Path,
    head: &str,
    decided: &str,
    cache: &mut PatchIdCache,
) -> Result<Option<BadgeMergeEvidence>, GitError> {
    if !has_commit(repo, head)? || !has_commit(repo, decided)? {
        return Ok(None);
    }
    if is_ancestor(repo, head, decided)? {
        return Ok(Some(BadgeMergeEvidence::Ancestor));
    }
    let Some(base) = merge_base(repo, head, decided)? else {
        return Ok(None);
    };
    let landed = non_merge_commits(repo, decided, &base, MAX_MERGE_CHECK_COMMITS)?;
    if landed.is_empty() {
        return Ok(None);
    }
    let landed_ids = cache.of(repo, &landed)?;
    if landed_ids.is_empty() {
        return Ok(None);
    }
    // Check 2: one more than the bound is listed, so a request past it is
    // recognised and left to check 3 rather than judged by a part of it.
    let request = non_merge_commits(repo, head, &base, MAX_MERGE_CHECK_COMMITS + 1)?;
    if request.len() <= MAX_MERGE_CHECK_COMMITS {
        let request_ids = cache.of(repo, &request)?;
        let with_patch: Vec<&String> = request
            .iter()
            .filter(|commit| cache.ids.get(*commit).is_some_and(Option::is_some))
            .collect();
        if !with_patch.is_empty() && request_ids.is_subset(&landed_ids) {
            return Ok(Some(BadgeMergeEvidence::PatchIds));
        }
    }
    // Check 3: the request's whole change as one patch.
    if let Some(combined) = git::diff_patch_id(repo, &base, head)? {
        if landed_ids.contains(&combined) {
            return Ok(Some(BadgeMergeEvidence::CombinedPatchId));
        }
    }
    Ok(None)
}

/// The `SessionPullRequestMergeObserved` events for the `candidates` of
/// `repo` that its checkout shows merged ([`deciding_commit`],
/// [`merge_evidence`]), in the order given. A candidate of another
/// repository (no remote of `repo` gives its fingerprint) is skipped, as is
/// one whose repository has neither its base branch nor a remote `HEAD` in
/// this checkout.
pub fn merge_observations(
    session_id: &str,
    repo: &Path,
    candidates: &[MergeCandidate],
    timestamp: u64,
) -> Result<Vec<SessionEvent>, GitError> {
    // The deciding commit depends on the repository and the base branch,
    // and several candidates usually share both.
    let mut deciding: HashMap<(&str, Option<&str>), Option<String>> = HashMap::new();
    let mut cache = PatchIdCache::default();
    let mut events = Vec::new();
    for candidate in candidates {
        if !is_object_id(&candidate.head_sha) {
            continue;
        }
        let key = (
            candidate.repo_fingerprint.as_str(),
            candidate.base_branch.as_deref(),
        );
        let decided = match deciding.get(&key) {
            Some(decided) => decided.clone(),
            None => {
                let decided = deciding_commit(repo, key.0, key.1)?;
                deciding.insert(key, decided.clone());
                decided
            }
        };
        let Some(decided) = decided else {
            continue;
        };
        if let Some(evidence) =
            merge_evidence_with(repo, &candidate.head_sha, &decided, &mut cache)?
        {
            events.push(merge_observed_event(
                session_id, candidate, evidence, timestamp,
            ));
        }
    }
    Ok(events)
}

/// A `SessionPullRequestMergeObserved` event.
pub fn merge_observed_event(
    session_id: &str,
    candidate: &MergeCandidate,
    evidence: BadgeMergeEvidence,
    timestamp: u64,
) -> SessionEvent {
    SessionEvent::SessionPullRequestMergeObserved(SessionPullRequestMergeObservedEvent {
        session_id: session_id.as_bytes().to_vec(),
        repo_fingerprint: candidate.repo_fingerprint.as_bytes().to_vec(),
        forge_kind: candidate.forge_kind,
        pr_number: candidate.number,
        head_sha: candidate.head_sha.as_bytes().to_vec(),
        evidence,
        timestamp,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Remote names and base branches share one rule: plain ref names only,
    /// so neither can reach `git` as an option or as revision syntax.
    #[test]
    fn only_plain_ref_names_are_read() {
        for name in [
            "origin",
            "upstream",
            "fork-2",
            "team/fork",
            "a.b",
            "main",
            "release/1.2",
            "feature_x",
            "HEAD",
        ] {
            assert!(is_plain_ref_name(name), "{name}");
        }
        let too_long = "a".repeat(ah_rest_api_contract::MAX_PLAIN_REF_NAME_BYTES + 1);
        for name in [
            "",
            "-x",
            "--upload-pack=evil",
            ".hidden",
            "a/.b",
            "a..b",
            "a@{1}",
            "@",
            "a b",
            "a^",
            "a~1",
            "a:b",
            "a*",
            "a?",
            "a[",
            "a\\b",
            "a/",
            "/a",
            "a//b",
            "a.",
            "a.lock",
            "a.lock/b",
            "a\u{7}",
            "a\nb",
            "a\u{7f}",
            too_long.as_str(),
        ] {
            assert!(!is_plain_ref_name(name), "{name:?}");
        }
    }
}
