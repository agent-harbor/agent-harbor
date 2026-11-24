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
//! The same rule decides for the daemon's periodic detector (badge milestone
//! M6, § "Periodic detection"), which reads the branch tips from the
//! repository state fetcher's model of the remote ([`RemoteModelTips`])
//! instead of a checkout's remote-tracking refs, and runs the checks in the
//! fetcher's mirror: [`deciding_commit`] takes the source of branch tips
//! ([`BranchTipSource`]) and [`merge_evidence_in`] the repository the checks
//! read ([`MergeGit`]), so the two detectors cannot disagree.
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
use ah_rest_api_contract::telemetry_badge::BadgeMergeObservation;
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

/// A source of the branch tips the commit that decides a request's merge is
/// read from ([`deciding_commit`]). Two exist, so the finalization check and
/// the periodic detector decide by one rule
/// (`specs/Public-Telemetry-Badges.md` § "Merges observed in Git", "Target
/// branch" and "Periodic detection"):
///
/// * a checkout's remote-tracking refs: a [`Path`] (or [`std::path::PathBuf`])
///   is the checkout itself, read as the finalization check reads it;
/// * the repository state fetcher's model of the remote, what its last round
///   confirmed: [`RemoteModelTips`].
///
/// Both methods are asked only with a [plain ref name](is_plain_ref_name)
/// (the caller checks it), for the request's repository fingerprint.
pub trait BranchTipSource {
    /// The tip of `branch` of the request's repository (the one whose
    /// fingerprint is `repo_fingerprint`), `None` when this source does not
    /// have that branch of it.
    fn branch_tip(&self, repo_fingerprint: &str, branch: &str) -> Result<Option<String>, GitError>;

    /// The tip of the default branch of the request's repository, `None`
    /// when this source does not know it.
    fn default_tip(&self, repo_fingerprint: &str) -> Result<Option<String>, GitError>;
}

/// The checkout's remotes, `origin` first and then by name (the order
/// [`git::remote_urls`] gives), whose canonical URL gives `repo_fingerprint`:
/// the request's repository as the checkout names it. Only plain ref names:
/// no other remote name is ever placed in a ref.
fn fingerprint_remotes(repo: &Path, repo_fingerprint: &str) -> Vec<String> {
    git::remote_urls(repo)
        .into_iter()
        .filter(|(name, url)| {
            is_plain_ref_name(name)
                && canonicalize_remote(url).is_some_and(|canonical| {
                    RepoIdentity::Remote(canonical).repo_fingerprint() == repo_fingerprint
                })
        })
        .map(|(name, _)| name)
        .collect()
}

/// The first of `remotes` that has `refs/remotes/<remote>/<branch>`, and the
/// commit it names.
fn first_remote_tracking_commit(
    repo: &Path,
    remotes: &[String],
    branch: &str,
) -> Result<Option<String>, GitError> {
    for name in remotes {
        if let Some(commit) = remote_tracking_commit(repo, name, branch)? {
            return Ok(Some(commit));
        }
    }
    Ok(None)
}

/// A checkout's remote-tracking refs (M3's finalization check): the branch
/// `refs/remotes/<remote>/<branch>` names, and the default branch
/// `refs/remotes/<remote>/HEAD` names, for the first remote of the request's
/// repository that has the ref. Nothing is fetched and local branches are
/// never read.
impl BranchTipSource for Path {
    fn branch_tip(&self, repo_fingerprint: &str, branch: &str) -> Result<Option<String>, GitError> {
        if !is_plain_ref_name(branch) {
            return Ok(None);
        }
        first_remote_tracking_commit(self, &fingerprint_remotes(self, repo_fingerprint), branch)
    }

    fn default_tip(&self, repo_fingerprint: &str) -> Result<Option<String>, GitError> {
        first_remote_tracking_commit(self, &fingerprint_remotes(self, repo_fingerprint), "HEAD")
    }
}

impl BranchTipSource for std::path::PathBuf {
    fn branch_tip(&self, repo_fingerprint: &str, branch: &str) -> Result<Option<String>, GitError> {
        self.as_path().branch_tip(repo_fingerprint, branch)
    }

    fn default_tip(&self, repo_fingerprint: &str) -> Result<Option<String>, GitError> {
        self.as_path().default_tip(repo_fingerprint)
    }
}

/// The repository state fetcher's model of one remote
/// (`specs/Repository-State-Fetcher.md` § "The published model"): its
/// branches and their tips, and its default branch's tip, as its last
/// successful round confirmed them. The periodic detector builds it from the
/// fetcher's store; this crate does not depend on the fetcher.
///
/// It answers only for the repository whose fingerprint is its own
/// (`repo_fingerprint`, which the consumer computes from the remote's
/// canonical form), so a request of another repository is never decided by
/// it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemoteModelTips {
    /// The fingerprint of the remote's canonical form.
    pub repo_fingerprint: String,
    /// Each branch (without `refs/heads/`) and its tip.
    pub branches: std::collections::BTreeMap<String, String>,
    /// The default branch's tip, `None` when the remote advertises none.
    pub default_tip: Option<String>,
}

impl BranchTipSource for RemoteModelTips {
    fn branch_tip(&self, repo_fingerprint: &str, branch: &str) -> Result<Option<String>, GitError> {
        if repo_fingerprint != self.repo_fingerprint || !is_plain_ref_name(branch) {
            return Ok(None);
        }
        Ok(self.branches.get(branch).filter(|tip| is_object_id(tip)).cloned())
    }

    fn default_tip(&self, repo_fingerprint: &str) -> Result<Option<String>, GitError> {
        if repo_fingerprint != self.repo_fingerprint {
            return Ok(None);
        }
        Ok(self.default_tip.clone().filter(|tip| is_object_id(tip)))
    }
}

/// The commit that decides whether a request of the repository whose
/// fingerprint is `repo_fingerprint` is merged, read from `source` (a
/// checkout's remote-tracking refs or the fetcher's model of the remote;
/// [`BranchTipSource`]); `None` when `source` cannot decide it.
///
/// 1. when `base_branch` (the request's target branch, recorded from the
///    command that opened or edited it) is known, that branch's tip: for a
///    checkout, the commit `refs/remotes/<remote>/<base_branch>` names for
///    the first remote of the request's repository (`origin` first, then by
///    name) that has that ref, the target branch as the checkout last
///    fetched it; for the fetcher's model, the branch's tip as its last
///    round confirmed it;
/// 2. otherwise, and also when the base is known but `source` does not have
///    that branch (a checkout that never fetched it, a branch deleted after
///    the merge, a remote that has no such branch), the default branch's
///    tip: for a checkout, the commit `refs/remotes/<remote>/HEAD` names for
///    the first such remote that has one. An absent base branch counts as an
///    unknown base.
///
/// A base whose name is not a [plain ref name](is_plain_ref_name) counts as
/// unknown, and a remote whose name is not one is never read, so the only
/// argument `git` receives is a full `refs/…` name of plain components:
/// never an option and never revision syntax. Local branches are never
/// read.
///
/// This is the one place that says which branch decides
/// (`specs/Public-Telemetry-Badges.md` § "Merges observed in Git", "Target
/// branch"): every check, at finalization or periodic, is made against the
/// commit it returns.
pub fn deciding_commit<S: BranchTipSource + ?Sized>(
    source: &S,
    repo_fingerprint: &str,
    base_branch: Option<&str>,
) -> Result<Option<String>, GitError> {
    if let Some(base) = base_branch.filter(|base| is_plain_ref_name(base)) {
        if let Some(commit) = source.branch_tip(repo_fingerprint, base)? {
            return Ok(Some(commit));
        }
    }
    source.default_tip(repo_fingerprint)
}

/// The commit `refs/remotes/<remote>/<branch>` names, `None` when the
/// checkout has no such ref. Both names are plain ref names (or `HEAD`;
/// [`deciding_commit`] checks them), so the argument is a full ref name:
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

/// The Git reads the merge checks make ([`merge_evidence_in`]), so the same
/// checks run in a session's checkout (a [`Path`], at finalization) and in
/// the repository state fetcher's mirror of the remote (the periodic
/// detector's reader, which implements this over the fetcher's read-only
/// `MirrorReader`). Every commit argument is a full object id the caller
/// checked ([`is_object_id`]); no implementation fetches anything.
pub trait MergeGit {
    /// Whether the repository holds `sha` as a commit object.
    fn has_commit(&self, sha: &str) -> Result<bool, GitError>;

    /// Whether `ancestor` is an ancestor of (or equal to) `descendant`.
    fn is_ancestor(&self, ancestor: &str, descendant: &str) -> Result<bool, GitError>;

    /// The best common ancestor of `a` and `b`, `None` when their histories
    /// share none.
    fn merge_base(&self, a: &str, b: &str) -> Result<Option<String>, GitError>;

    /// The non-merge commits reachable from `tip` and not from `base`, newest
    /// first, at most `limit` of them.
    fn non_merge_commits(
        &self,
        tip: &str,
        base: &str,
        limit: usize,
    ) -> Result<Vec<String>, GitError>;

    /// The blinded patch id ([`crate::patch_id_digest`] of `git patch-id
    /// --stable` over the commit's `git diff-tree -p -r -M --root` patch) of
    /// each of `commits` that has one, keyed by commit id.
    fn patch_ids(&self, commits: &[&str]) -> Result<HashMap<String, String>, GitError>;

    /// The blinded patch id of the whole change from `from` to `to` (`git
    /// diff-tree -p -r -M from to`, under the options of [`Self::patch_ids`]),
    /// `None` when the trees are equal.
    fn diff_patch_id(&self, from: &str, to: &str) -> Result<Option<String>, GitError>;
}

/// A checkout, read through this crate's hardened plumbing.
impl MergeGit for Path {
    fn has_commit(&self, sha: &str) -> Result<bool, GitError> {
        has_commit(self, sha)
    }

    fn is_ancestor(&self, ancestor: &str, descendant: &str) -> Result<bool, GitError> {
        is_ancestor(self, ancestor, descendant)
    }

    fn merge_base(&self, a: &str, b: &str) -> Result<Option<String>, GitError> {
        merge_base(self, a, b)
    }

    fn non_merge_commits(
        &self,
        tip: &str,
        base: &str,
        limit: usize,
    ) -> Result<Vec<String>, GitError> {
        non_merge_commits(self, tip, base, limit)
    }

    fn patch_ids(&self, commits: &[&str]) -> Result<HashMap<String, String>, GitError> {
        git::patch_ids(self, commits)
    }

    fn diff_patch_id(&self, from: &str, to: &str) -> Result<Option<String>, GitError> {
        git::diff_patch_id(self, from, to)
    }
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
/// request's merge base largely overlap). The finalization check keeps one
/// for one finalization; the periodic detector keeps one per remote for the
/// life of the process, so each commit of a deciding branch is diffed once
/// (`specs/Repository-State-Fetcher.md` § "Badge merge detection", step 5).
/// It holds digests only, never a patch.
#[derive(Debug, Default)]
pub struct PatchIdCache {
    /// Commit id to its blinded patch id; `None` for a commit with none
    /// (an empty commit).
    ids: HashMap<String, Option<String>>,
}

impl PatchIdCache {
    /// How many commits it holds.
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    /// Whether it holds none.
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    /// Forget every commit (a bound on a long-lived cache's size).
    pub fn clear(&mut self) {
        self.ids.clear();
    }

    /// The patch ids of `commits` (those that have one), reading the
    /// commits not read before in one batch.
    fn of<G: MergeGit + ?Sized>(
        &mut self,
        git: &G,
        commits: &[String],
    ) -> Result<HashSet<String>, GitError> {
        let missing: Vec<&str> = commits
            .iter()
            .filter(|commit| !self.ids.contains_key(*commit))
            .map(String::as_str)
            .collect();
        if !missing.is_empty() {
            let mut read = git.patch_ids(&missing)?;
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
    merge_evidence_in(repo, head, decided, &mut PatchIdCache::default())
}

/// [`merge_evidence`] in any repository the checks can read ([`MergeGit`]:
/// a checkout, or the fetcher's mirror), with the patch ids cached in
/// `cache`, which must hold ids of that repository's commits only. This is
/// the one implementation of the three checks: the finalization check and
/// the periodic detector both call it.
pub fn merge_evidence_in<G: MergeGit + ?Sized>(
    git: &G,
    head: &str,
    decided: &str,
    cache: &mut PatchIdCache,
) -> Result<Option<BadgeMergeEvidence>, GitError> {
    if !is_object_id(head) || !is_object_id(decided) {
        return Ok(None);
    }
    if !git.has_commit(head)? || !git.has_commit(decided)? {
        return Ok(None);
    }
    if git.is_ancestor(head, decided)? {
        return Ok(Some(BadgeMergeEvidence::Ancestor));
    }
    let Some(base) = git.merge_base(head, decided)? else {
        return Ok(None);
    };
    let landed = git.non_merge_commits(decided, &base, MAX_MERGE_CHECK_COMMITS)?;
    if landed.is_empty() {
        return Ok(None);
    }
    let landed_ids = cache.of(git, &landed)?;
    if landed_ids.is_empty() {
        return Ok(None);
    }
    // Check 2: one more than the bound is listed, so a request past it is
    // recognised and left to check 3 rather than judged by a part of it.
    let request = git.non_merge_commits(head, &base, MAX_MERGE_CHECK_COMMITS + 1)?;
    if request.len() <= MAX_MERGE_CHECK_COMMITS {
        let request_ids = cache.of(git, &request)?;
        let with_patch: Vec<&String> = request
            .iter()
            .filter(|commit| cache.ids.get(*commit).is_some_and(Option::is_some))
            .collect();
        if !with_patch.is_empty() && request_ids.is_subset(&landed_ids) {
            return Ok(Some(BadgeMergeEvidence::PatchIds));
        }
    }
    // Check 3: the request's whole change as one patch.
    if let Some(combined) = git.diff_patch_id(&base, head)? {
        if landed_ids.contains(&combined) {
            return Ok(Some(BadgeMergeEvidence::CombinedPatchId));
        }
    }
    Ok(None)
}

/// Judge one candidate by the shared rule: the commit that decides
/// ([`deciding_commit`], read from `tips`), then the three checks
/// ([`merge_evidence_in`], in `git`). `None` when `tips` cannot decide the
/// request or the deciding commit does not contain it. Answers the deciding
/// commit with the evidence, so a caller can tell when the deciding branch
/// moved.
pub fn judge_candidate<T: BranchTipSource + ?Sized, G: MergeGit + ?Sized>(
    tips: &T,
    git: &G,
    candidate: &MergeCandidate,
    cache: &mut PatchIdCache,
) -> Result<(Option<String>, Option<BadgeMergeEvidence>), GitError> {
    if !is_object_id(&candidate.head_sha) {
        return Ok((None, None));
    }
    let Some(decided) = deciding_commit(
        tips,
        &candidate.repo_fingerprint,
        candidate.base_branch.as_deref(),
    )?
    else {
        return Ok((None, None));
    };
    let evidence = merge_evidence_in(git, &candidate.head_sha, &decided, cache)?;
    Ok((Some(decided), evidence))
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
        if let Some(evidence) = merge_evidence_in(repo, &candidate.head_sha, &decided, &mut cache)?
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

/// The session-less merge observation the periodic detector makes
/// (`specs/Public-Telemetry-Badges.md` §2 item 2, "Session-less merge
/// observations"): the fields of `SessionPullRequestMergeObserved` without
/// the session, `timestamp` being when the fetcher round that showed the
/// merge confirmed it. Only blinded fields: the base branch the candidate
/// carries is dropped here.
pub fn session_less_observation(
    candidate: &MergeCandidate,
    evidence: BadgeMergeEvidence,
    timestamp: u64,
) -> BadgeMergeObservation {
    BadgeMergeObservation {
        repo_fingerprint: candidate.repo_fingerprint.clone(),
        forge_kind: candidate.forge_kind,
        pr_number: candidate.number,
        head_sha: candidate.head_sha.clone(),
        evidence,
        timestamp,
    }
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

    fn fingerprint(seed: char) -> String {
        seed.to_string().repeat(64)
    }

    fn model() -> RemoteModelTips {
        RemoteModelTips {
            repo_fingerprint: fingerprint('a'),
            branches: [
                ("main".to_string(), "1".repeat(40)),
                ("dev".to_string(), "2".repeat(40)),
                ("release/1.2".to_string(), "3".repeat(40)),
                ("broken".to_string(), "not-a-commit".to_string()),
            ]
            .into_iter()
            .collect(),
            default_tip: Some("1".repeat(40)),
        }
    }

    /// The fetcher's model decides by the recorded base branch when the
    /// remote has it, else by the default branch.
    #[test]
    fn the_model_decides_by_the_recorded_base_else_the_default_branch() {
        let tips = model();
        let repo = fingerprint('a');
        let decide = |base: Option<&str>| deciding_commit(&tips, &repo, base).expect("decide");
        assert_eq!(decide(Some("dev")), Some("2".repeat(40)), "the base branch");
        assert_eq!(decide(Some("release/1.2")), Some("3".repeat(40)));
        assert_eq!(decide(None), Some("1".repeat(40)), "no base: the default");
        assert_eq!(
            decide(Some("gone")),
            Some("1".repeat(40)),
            "a base the remote does not have counts as unknown"
        );
        assert_eq!(
            decide(Some("broken")),
            Some("1".repeat(40)),
            "a tip that is not an object id is no tip"
        );
        for not_plain in ["-x", "a..b", "dev^", "HEAD@{1}", ""] {
            assert_eq!(
                decide(Some(not_plain)),
                Some("1".repeat(40)),
                "{not_plain:?} is not read"
            );
        }
    }

    /// The model answers only for its own repository, and a remote without
    /// a default branch decides only by a base it has.
    #[test]
    fn the_model_answers_only_for_its_own_repository() {
        let tips = model();
        let other = fingerprint('b');
        assert_eq!(
            deciding_commit(&tips, &other, Some("dev")).expect("decide"),
            None
        );
        assert_eq!(deciding_commit(&tips, &other, None).expect("decide"), None);
        let headless = RemoteModelTips {
            default_tip: None,
            ..model()
        };
        let repo = fingerprint('a');
        assert_eq!(
            deciding_commit(&headless, &repo, Some("dev")).expect("decide"),
            Some("2".repeat(40))
        );
        assert_eq!(
            deciding_commit(&headless, &repo, None).expect("decide"),
            None
        );
        assert_eq!(
            deciding_commit(&headless, &repo, Some("gone")).expect("decide"),
            None
        );
    }

    /// The session-less observation carries the candidate's blinded fields
    /// and nothing of its base branch.
    #[test]
    fn a_session_less_observation_drops_the_base_branch() {
        let candidate = MergeCandidate {
            repo_fingerprint: fingerprint('a'),
            forge_kind: BadgeForgeKind::Github,
            number: 7,
            head_sha: "4".repeat(40),
            base_branch: Some("secret-release-train".to_string()),
        };
        let observation =
            session_less_observation(&candidate, BadgeMergeEvidence::PatchIds, 1_800_000_000);
        let json = serde_json::to_string(&observation).expect("json");
        assert!(!json.contains("secret-release-train"), "{json}");
        assert_eq!(observation.pr_number, 7);
        assert_eq!(observation.timestamp, 1_800_000_000);
        assert_eq!(observation.evidence, BadgeMergeEvidence::PatchIds);
    }
}
