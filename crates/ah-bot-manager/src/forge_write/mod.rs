// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Forge-neutral write client for server-initiated workflows.
//!
//! The agents-to-dev promotion workflow, PR-gated landing-branch publication
//! and other server-side writers need to change forge state: create a branch
//! only if it is absent, open and merge pull requests, delete branches. The
//! governing decision and its prerequisites are in
//! `specs/Server-Initiated-Workflows.md` (Agents-to-dev Promotion,
//! prerequisite); the procedure the operations serve is the Metacraft
//! [promotion procedure](https://github.com/metacraft-labs/metacraft-dev-guidelines/blob/latest/policies/how-to-promote-agents-to-dev.md).
//!
//! # Outcome model
//!
//! Every write is idempotent in the sense the spec's "Idempotent effects" and
//! "Unknown is not done" rules require:
//!
//! - A write whose response is lost (transport failure, timeout, a 5xx after
//!   the forge may already have applied it) is **resolved by lookup**, never by
//!   repeating the write. Each write has a `resolve_*` counterpart that performs
//!   exactly that lookup; callers that persisted an intent before an
//!   interruption call it directly on resume.
//! - The lookup reports the effect as applied (the ordinary success outcome),
//!   as definitely not applied ([`ForgeError::NotApplied`], safe to retry under
//!   the same idempotency key), or, when the lookup itself fails, as
//!   [`ForgeError::OutcomeUnknown`]. A failing lookup is never read as absence.
//! - Read operations distinguish "absent" (`Ok(None)` / an empty list, only
//!   from a definite forge answer) from "could not observe"
//!   ([`ForgeError::ObservationUnknown`]).
//!
//! Benign races are outcomes, not errors: creating a branch that already
//! exists returns [`CreateBranchOutcome::AlreadyExists`] with the existing
//! tip, deleting an absent branch returns [`DeleteBranchOutcome::AlreadyAbsent`],
//! and opening a pull request for a head and base that already have an open one
//! returns [`CreatePullRequestOutcome::AlreadyOpen`].
//!
//! # Implementations
//!
//! - [`crate::adapters::github::GitHubForgeWriteClient`] — GitHub REST, sharing
//!   the GitHub adapter's installation-token cache, per-installation limiter
//!   and secondary-rate-limit pause state.
//! - [`fake::FakeForge`] — a deterministic GitHub-REST-compatible fake served
//!   over a real bare Git repository, for tests (see its module docs for why a
//!   fake is justified).

pub mod fake;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// A repository on a forge, identified forge-neutrally by owner and name.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ForgeRepo {
    /// Owning account or organisation.
    pub owner: String,
    /// Repository name.
    pub name: String,
}

impl ForgeRepo {
    /// Construct from owner and name.
    pub fn new(owner: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            owner: owner.into(),
            name: name.into(),
        }
    }
}

impl std::fmt::Display for ForgeRepo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.owner, self.name)
    }
}

/// A branch and its tip commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchRef {
    /// Branch name without `refs/heads/`.
    pub name: String,
    /// Full SHA of the tip commit.
    pub sha: String,
}

/// Lifecycle state of a pull request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PullRequestState {
    /// Open, not merged.
    Open,
    /// Closed without being merged.
    Closed,
    /// Merged (and therefore closed).
    Merged,
}

/// A pull request as the write client observes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequest {
    /// Forge-assigned number.
    pub number: u64,
    /// Lifecycle state.
    pub state: PullRequestState,
    /// Head branch name.
    pub head_branch: String,
    /// Head commit SHA (the branch tip while open; frozen once closed).
    pub head_sha: String,
    /// Base branch name.
    pub base_branch: String,
    /// The merge commit, present exactly when `state` is `Merged`.
    pub merge_commit_sha: Option<String>,
    /// Title.
    pub title: String,
    /// Body text (empty when the forge reports none).
    pub body: String,
    /// Browser URL, for reports.
    pub url: String,
}

/// A pull request to open.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewPullRequest {
    /// Head branch (same repository).
    pub head_branch: String,
    /// Base branch.
    pub base_branch: String,
    /// Title.
    pub title: String,
    /// Body.
    pub body: String,
}

/// State of one check on a pull request's head commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckState {
    /// Reported and not finished (queued, in progress, or a pending status).
    Pending,
    /// Finished successfully (success, neutral or skipped).
    Success,
    /// Finished unsuccessfully (failure, error, cancelled, timed out, ...).
    Failure,
    /// Required by the base branch but not reported on the head at all yet.
    Missing,
}

/// One check (a check run or a commit status context) on a head commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckStatus {
    /// Check-run name or status context.
    pub name: String,
    /// Current state.
    pub state: CheckState,
    /// Whether the base branch requires it.
    pub required: bool,
}

/// Merge readiness of a pull request: its required checks and approvals.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestStatus {
    /// The pull request the status was read for.
    pub pull_request: PullRequest,
    /// Every check reported on the head commit, plus each required check not
    /// reported yet (as [`CheckState::Missing`]), sorted by name.
    pub checks: Vec<CheckStatus>,
    /// Reviewers whose latest decisive review approves.
    pub approvals: u32,
    /// Whether some reviewer's latest decisive review requests changes.
    pub changes_requested: bool,
    /// Approving reviews the base branch's rules require (0 when none).
    pub required_approvals: u32,
    /// Commits on the base branch that the head lacks; `None` when the pull
    /// request is not open (it is then not meaningful).
    pub behind_by: Option<u32>,
}

impl PullRequestStatus {
    /// True when every required check succeeded.
    pub fn required_checks_passed(&self) -> bool {
        self.checks
            .iter()
            .filter(|c| c.required)
            .all(|c| c.state == CheckState::Success)
    }

    /// True when the approvals requirement is met and nothing requests changes.
    pub fn approvals_satisfied(&self) -> bool {
        !self.changes_requested && self.approvals >= self.required_approvals
    }

    /// True when the head contains the base tip.
    pub fn up_to_date(&self) -> bool {
        self.behind_by == Some(0)
    }
}

/// Result of [`ForgeWriteClient::create_branch_if_absent`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CreateBranchOutcome {
    /// The branch now exists at the requested SHA. After an ambiguous write
    /// this is reported when the lookup finds the branch at that SHA: whether
    /// this call or a concurrent one with the same SHA created it is
    /// indistinguishable and immaterial.
    Created {
        /// The requested tip.
        sha: String,
    },
    /// The name was already taken; `sha` is the existing tip (a race winner's,
    /// or a branch from earlier).
    AlreadyExists {
        /// The existing tip.
        sha: String,
    },
}

/// Result of [`ForgeWriteClient::delete_branch`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeleteBranchOutcome {
    /// The branch was deleted (or, after an ambiguous write, is now absent).
    Deleted,
    /// The branch did not exist.
    AlreadyAbsent,
}

/// Result of [`ForgeWriteClient::create_pull_request`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CreatePullRequestOutcome {
    /// The pull request was opened (or, after an ambiguous write, an open one
    /// for the head and base now exists).
    Created(PullRequest),
    /// An open pull request for the same head and base already existed and is
    /// reused.
    AlreadyOpen(PullRequest),
}

impl CreatePullRequestOutcome {
    /// The pull request either way.
    pub fn pull_request(&self) -> &PullRequest {
        match self {
            Self::Created(pr) | Self::AlreadyOpen(pr) => pr,
        }
    }
}

/// Result of [`ForgeWriteClient::merge_pull_request`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MergeOutcome {
    /// This call merged it with a merge commit (or, after an ambiguous write,
    /// the lookup found it merged).
    Merged {
        /// The merge commit on the base branch.
        merge_commit_sha: String,
    },
    /// It was already merged before this call.
    AlreadyMerged {
        /// The merge commit on the base branch.
        merge_commit_sha: String,
    },
    /// The head lacks base commits; merge the base in first. Nothing was
    /// written.
    NotUpToDate {
        /// Base commits the head lacks.
        behind_by: u32,
    },
    /// The head is no longer the SHA the caller verified. Nothing was written.
    HeadMoved {
        /// The current head SHA.
        actual_head_sha: String,
    },
    /// It is closed without merging; it is reported, never reopened.
    Closed,
    /// The forge refused the merge (failing or pending required checks,
    /// missing approvals, conflicts). Nothing was written.
    Blocked {
        /// The forge's reason.
        reason: String,
    },
}

/// Errors of the forge write client.
///
/// [`Self::ObservationUnknown`] and [`Self::OutcomeUnknown`] are the spec's
/// `unknown`: they block the affected action and are never convergence.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ForgeError {
    /// A read failed (transport error, server error): the state is unknown.
    /// Never to be read as "absent".
    #[error("forge observation unknown: {reason}")]
    ObservationUnknown {
        /// What failed.
        reason: String,
    },
    /// A write's response was lost and the lookup that should resolve it also
    /// failed: the write may or may not have been applied.
    #[error("forge write {operation} outcome unknown: {reason}")]
    OutcomeUnknown {
        /// The write (`create_branch`, `create_pull_request`, `merge`, `delete_branch`).
        operation: &'static str,
        /// The write and lookup failures.
        reason: String,
    },
    /// A write's response was lost and the lookup shows it was not applied.
    /// Retrying under the same idempotency key is safe.
    #[error("forge write {operation} not applied: {reason}")]
    NotApplied {
        /// The write.
        operation: &'static str,
        /// The write failure.
        reason: String,
    },
    /// The forge definitively refused the request (validation, permissions,
    /// authentication). Nothing was written.
    #[error("forge rejected the request: {status}: {message}")]
    Rejected {
        /// HTTP status.
        status: u16,
        /// The forge's message.
        message: String,
    },
    /// The installation is paused by a secondary rate limit; nothing was sent.
    /// The caller waits and re-evaluates after `until_unix`.
    #[error("forge installation paused until {until_unix}")]
    Paused {
        /// Unix seconds at which the pause ends.
        until_unix: i64,
    },
    /// The request is malformed locally (bad branch name, bad install record).
    #[error("invalid forge request: {0}")]
    Invalid(String),
}

impl ForgeError {
    /// True for the two `unknown` variants.
    pub fn is_unknown(&self) -> bool {
        matches!(
            self,
            Self::ObservationUnknown { .. } | Self::OutcomeUnknown { .. }
        )
    }
}

/// Forge-neutral write client. See the module documentation for the outcome
/// model; every method addresses one repository and is safe to call
/// concurrently.
#[async_trait]
pub trait ForgeWriteClient: Send + Sync {
    /// Look up one branch. `Ok(None)` only when the forge says it is absent.
    async fn get_branch(
        &self,
        repo: &ForgeRepo,
        branch: &str,
    ) -> Result<Option<BranchRef>, ForgeError>;

    /// List the branches whose names start with `prefix`, with their tips,
    /// sorted by name. Follows pagination to the end.
    async fn list_branches_with_prefix(
        &self,
        repo: &ForgeRepo,
        prefix: &str,
    ) -> Result<Vec<BranchRef>, ForgeError>;

    /// Create `branch` at `sha` only if no branch of that name exists.
    async fn create_branch_if_absent(
        &self,
        repo: &ForgeRepo,
        branch: &str,
        sha: &str,
    ) -> Result<CreateBranchOutcome, ForgeError>;

    /// Resolve a [`Self::create_branch_if_absent`] whose outcome was lost, by
    /// lookup only.
    async fn resolve_create_branch(
        &self,
        repo: &ForgeRepo,
        branch: &str,
        sha: &str,
    ) -> Result<CreateBranchOutcome, ForgeError>;

    /// Delete `branch`.
    async fn delete_branch(
        &self,
        repo: &ForgeRepo,
        branch: &str,
    ) -> Result<DeleteBranchOutcome, ForgeError>;

    /// Resolve a [`Self::delete_branch`] whose outcome was lost, by lookup only.
    async fn resolve_delete_branch(
        &self,
        repo: &ForgeRepo,
        branch: &str,
    ) -> Result<DeleteBranchOutcome, ForgeError>;

    /// Every pull request from `head_branch` into `base_branch`, in any state
    /// (open, closed, merged), sorted by number.
    async fn find_pull_requests(
        &self,
        repo: &ForgeRepo,
        head_branch: &str,
        base_branch: &str,
    ) -> Result<Vec<PullRequest>, ForgeError>;

    /// Look up one pull request by number.
    async fn get_pull_request(
        &self,
        repo: &ForgeRepo,
        number: u64,
    ) -> Result<Option<PullRequest>, ForgeError>;

    /// Open a (non-draft) pull request, reusing an open one for the same head
    /// and base.
    async fn create_pull_request(
        &self,
        repo: &ForgeRepo,
        request: &NewPullRequest,
    ) -> Result<CreatePullRequestOutcome, ForgeError>;

    /// Resolve a [`Self::create_pull_request`] whose outcome was lost, by
    /// lookup only.
    async fn resolve_create_pull_request(
        &self,
        repo: &ForgeRepo,
        request: &NewPullRequest,
    ) -> Result<CreatePullRequestOutcome, ForgeError>;

    /// Read required checks and approvals for a pull request.
    async fn pull_request_status(
        &self,
        repo: &ForgeRepo,
        number: u64,
    ) -> Result<PullRequestStatus, ForgeError>;

    /// Merge with a merge commit, only when the head is still
    /// `expected_head_sha` and contains the base tip (up to date).
    async fn merge_pull_request(
        &self,
        repo: &ForgeRepo,
        number: u64,
        expected_head_sha: &str,
    ) -> Result<MergeOutcome, ForgeError>;

    /// Resolve a [`Self::merge_pull_request`] whose outcome was lost, by lookup
    /// only.
    async fn resolve_merge_pull_request(
        &self,
        repo: &ForgeRepo,
        number: u64,
        expected_head_sha: &str,
    ) -> Result<MergeOutcome, ForgeError>;
}

/// Validate a branch name before it is put in a request path or ref.
///
/// Mirrors the parts of `git check-ref-format --branch` that matter for safety
/// here (<https://git-scm.com/docs/git-check-ref-format>): no empty name, no
/// leading `-` or `/`, no `..`, no control characters or the characters Git
/// forbids, no `.lock` suffix, no `@{`.
pub fn validate_branch_name(name: &str) -> Result<(), ForgeError> {
    let bad = name.is_empty()
        || name.starts_with('-')
        || name.starts_with('/')
        || name.ends_with('/')
        || name.ends_with('.')
        || name.ends_with(".lock")
        || name.contains("..")
        || name.contains("//")
        || name.contains("@{")
        || name == "@"
        || name
            .chars()
            .any(|c| c.is_control() || matches!(c, ' ' | '~' | '^' | ':' | '?' | '*' | '[' | '\\'));
    if bad {
        Err(ForgeError::Invalid(format!("invalid branch name {name:?}")))
    } else {
        Ok(())
    }
}

/// Validate a full hexadecimal object id (SHA-1 or SHA-256).
pub fn validate_sha(sha: &str) -> Result<(), ForgeError> {
    if (sha.len() == 40 || sha.len() == 64) && sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(ForgeError::Invalid(format!("invalid commit SHA {sha:?}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branch_name_validation() {
        for ok in ["agents-to-dev-2026-10-11", "a/b/c", "feature_x-2"] {
            assert!(validate_branch_name(ok).is_ok(), "{ok}");
        }
        for bad in [
            "", "-x", "a..b", "a b", "x.lock", "a//b", "a:b", "a@{1}", "/a", "a/",
        ] {
            assert!(validate_branch_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn sha_validation() {
        assert!(validate_sha(&"a".repeat(40)).is_ok());
        assert!(validate_sha(&"0".repeat(64)).is_ok());
        assert!(validate_sha("abc").is_err());
        assert!(validate_sha(&"g".repeat(40)).is_err());
    }
}
