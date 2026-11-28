// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Full workspace baselines and parked-repository session subsets (milestone
//! WA3 of `milestones/2026-10-06-Workspace-and-Execution-Profiles.milestones.org`).
//!
//! `specs/Workspace-Repositories.md` § "Full workspace starting points and
//! session subsets" is the normative text. In short:
//!
//! 1. A **baseline** is a prepared (materialized and built) workspace,
//!    captured immutably with `ah snapshot create` (by the provider the
//!    shared selection picks for its root) and recorded with its
//!    descriptor's cache key
//!    ([`ah_domain_types::workspace_starting_point`]).
//! 2. A **session instance** is a branch of the baseline's snapshot
//!    (`ah branch create --from-snapshot`), so the warm build outputs of every
//!    repository are present at their original paths. Inside the branch
//!    (`ah branch exec`), each repository outside the session's selection is
//!    renamed into `<session-root>/.ah-parked/<repo-id>`, one `rename(2)`
//!    each ([`finish`]). The store composes these operations through
//!    [`ops::SubsetOperations`]; it has no provider code of its own.
//! 3. The parking directory is one of the session sandbox's hidden paths; on a
//!    hosted executor the hidden paths also cover the baseline, the
//!    provider's private copies and the excluded repositories' shared Git
//!    stores ([`isolation`]).
//! 4. The layout is verified and the instance **published** before the
//!    session's first sandboxed command can start
//!    ([`view::PublishedSessionSubset`] is the only way to that command). A
//!    crash before publication leaves an unpublished instance whose branch
//!    cleanup deletes (`ah branch delete`); the next attempt branches the
//!    baseline again ([`abort_points`]).
//!
//! When no copy-on-write provider serves the baseline's root, preparation
//! materializes only the selected closure into a fresh directory and reports
//! the slower path with the reason.
//!
//! A view may also hold only a path subset of one selected repository
//! ([`focus`]): a coherent sparse working tree, focus-only (NSP6).

pub mod abort_points;
pub mod finish;
pub mod focus;
pub mod isolation;
pub mod layout;
pub mod ops;
pub mod view;

pub use finish::{CacheDelivery, FinishSubsetPlan, FinishSubsetReport, finish_subset};
pub use focus::{FOCUS_PARKING_DIR, ViewPathFocus};
pub use isolation::{ExecutorPlacement, SelectionIsolation, decide_selection_isolation};
pub use layout::{RepositoryLayout, TenantClonesCache, classify_repository};
pub use ops::{Capture, CreatedBranch, FinishTarget, SubsetOperations};
pub use view::{
    BaselineRecord, BuiltBaseline, CleanupReport, ClosureMaterializer, InstancePhase,
    InstanceRecord, PreparationPath, PublishedSessionSubset, SessionSubsetRequest,
    SessionSubsetStore, SubsetRepository,
};

/// Why preparing or cleaning up a session subset failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SessionSubsetError {
    /// The request is malformed (an unknown repository, a bad id).
    #[error("invalid session subset request: {0}")]
    InvalidRequest(String),
    /// A repository's Git layout is neither supported layout; the workspace
    /// is refused and left as it is.
    #[error("repository {repository} has an unsupported Git layout: {reason}")]
    UnsupportedLayout {
        /// The repository's path in the workspace.
        repository: String,
        /// What is wrong with it.
        reason: String,
    },
    /// A hosted session needs `enforced` isolation and the backend cannot
    /// give it.
    #[error(
        "selection_isolation = \"enforced\" needs a sandbox backend whose `filesystem` path-class \
         cell is measured; the {backend} backend's path-class cell on {host_os} is unmeasured \
         (\"☐ measure\" in the Sandbox Spec's backend admission matrix until SBP-M4 measures it)"
    )]
    EnforcedIsolationUnavailable {
        /// The backend (`devcontainer`, `vm`, ...).
        backend: String,
        /// The host OS.
        host_os: String,
    },
    /// A session that needs `enforced` isolation asked for part of a
    /// repository (a monorepo path subset), which version 1 cannot enforce.
    #[error(
        "a session that needs selection_isolation = \"enforced\" cannot be given part of \
         repository {repository}: a monorepo path subset is focus-only in version 1 \
         (NSP-AREQ11), because the repository's object store holds every path and the \
         excluded paths stay readable; enforced isolation applies to whole repositories only"
    )]
    EnforcedPathIsolation {
        /// The repository the path subset is of.
        repository: String,
    },
    /// No baseline has this id.
    #[error("no baseline {0}")]
    UnknownBaseline(String),
    /// A snapshot or branch operation failed.
    #[error("snapshot or branch operation: {0}")]
    Provider(String),
    /// The prepared instance does not have the layout its record promises.
    #[error("session subset verification failed: {0}")]
    Verification(String),
    /// The build recipe failed.
    #[error("build recipe failed: {0}")]
    Recipe(String),
    /// The session sandbox refused the view.
    #[error("session sandbox: {0}")]
    Sandbox(String),
    /// A filesystem operation failed.
    #[error("{context}: {error}")]
    Io {
        /// What was being done.
        context: String,
        /// The error.
        error: String,
    },
}

impl SessionSubsetError {
    pub(crate) fn io(context: impl Into<String>, error: impl std::fmt::Display) -> Self {
        Self::Io {
            context: context.into(),
            error: error.to_string(),
        }
    }
}
