// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What a narrowed selection guarantees (`specs/Workspace-Repositories.md`
//! § "What a narrowed selection guarantees").

use ah_domain_types::sandbox::{MatrixCell, SandboxKind, path_class_cell};
use serde::{Deserialize, Serialize};

use crate::SessionSubsetError;

/// Where the session runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExecutorPlacement {
    /// A hosted or shared executor: the selection is an access boundary.
    Hosted,
    /// A developer's own machine: the selection is a focus and speed aid.
    Developer,
}

/// The guarantee a session's selection carries, recorded per session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SelectionIsolation {
    /// Excluded repositories are unreadable through every path the executor
    /// holds (hosted executors).
    Enforced,
    /// Only the parking directory is hidden; the developer's checkout and
    /// cache stay readable.
    Focus,
}

impl SelectionIsolation {
    /// The spelling sessions record (`"enforced"`, `"focus"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Enforced => "enforced",
            Self::Focus => "focus",
        }
    }
}

/// Decide the isolation a session gets, before anything is prepared.
///
/// A hosted session needs `enforced`, which needs a sandbox backend whose
/// path-class cell in the Sandbox Spec's capability matrix is measured
/// ([`path_class_cell`]); `devcontainer` and `vm` refuse it until SBP-M4
/// measures them, and the refusal names the backend and the cell. A
/// developer session is `focus` on any backend.
pub fn decide_selection_isolation(
    placement: ExecutorPlacement,
    backend: SandboxKind,
    host_os: &str,
) -> Result<SelectionIsolation, SessionSubsetError> {
    match placement {
        ExecutorPlacement::Developer => Ok(SelectionIsolation::Focus),
        ExecutorPlacement::Hosted => match path_class_cell(backend, host_os) {
            MatrixCell::Measured => Ok(SelectionIsolation::Enforced),
            MatrixCell::Unmeasured => Err(SessionSubsetError::EnforcedIsolationUnavailable {
                backend: backend.as_str().to_string(),
                host_os: host_os.to_string(),
            }),
        },
    }
}
