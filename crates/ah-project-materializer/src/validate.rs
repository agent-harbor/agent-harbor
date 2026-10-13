// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The checks every plan passes before anything is written.
//!
//! `specs/Workspace-Repositories.md` §"Project materializer protocol": "Reject
//! unknown projects, path traversal, absolute or overlapping roots, symlinked
//! destinations, unsupported capabilities, and dependencies outside the
//! grant." These are the preparer's checks, shared by every adapter: a plan is
//! judged here, by the preparer, and a materializer is invoked only with a plan
//! that passed. [`validate_plan`] is pure except for reading the destination's
//! metadata (to find symlinks); it never creates, writes or removes anything.

use crate::protocol::{ClosureReason, Plan};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

/// Why a plan was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RefusalClass {
    /// A requested or referenced project is not in the catalog, or the plan
    /// is for projects that were not requested.
    UnknownProject,
    /// A requested repository is missing from the closure, or a reason or
    /// credential names a repository that is not in it.
    UnknownRepository,
    /// A path has a `..` component.
    PathTraversal,
    /// A path is absolute (or has a Windows prefix).
    AbsolutePath,
    /// A path is empty, has empty or `.` components, a backslash, a NUL, or
    /// a `.git` component.
    InvalidPath,
    /// Two repositories share a root, or one is inside another.
    OverlappingRoots,
    /// The destination, or an existing directory on the way to a repository
    /// root inside it, is a symbolic link.
    SymlinkedDestination,
    /// A needed capability is unknown or not granted.
    UnsupportedCapability,
    /// A repository of the closure is outside the repository grant.
    OutOfGrant,
    /// A `depends_on` entry names a repository outside the closure.
    UnknownDependency,
    /// Two closure entries have the same ID.
    DuplicateRepository,
    /// A member of a selected project is missing from the closure.
    IncompleteClosure,
    /// The plan was made from another snapshot than the one authorized.
    SnapshotMismatch,
}

impl RefusalClass {
    /// Every class.
    pub const ALL: [RefusalClass; 13] = [
        RefusalClass::UnknownProject,
        RefusalClass::UnknownRepository,
        RefusalClass::PathTraversal,
        RefusalClass::AbsolutePath,
        RefusalClass::InvalidPath,
        RefusalClass::OverlappingRoots,
        RefusalClass::SymlinkedDestination,
        RefusalClass::UnsupportedCapability,
        RefusalClass::OutOfGrant,
        RefusalClass::UnknownDependency,
        RefusalClass::DuplicateRepository,
        RefusalClass::IncompleteClosure,
        RefusalClass::SnapshotMismatch,
    ];

    /// A stable kebab-case name for diagnostics and reports.
    pub fn as_str(self) -> &'static str {
        match self {
            RefusalClass::UnknownProject => "unknown-project",
            RefusalClass::UnknownRepository => "unknown-repository",
            RefusalClass::PathTraversal => "path-traversal",
            RefusalClass::AbsolutePath => "absolute-path",
            RefusalClass::InvalidPath => "invalid-path",
            RefusalClass::OverlappingRoots => "overlapping-roots",
            RefusalClass::SymlinkedDestination => "symlinked-destination",
            RefusalClass::UnsupportedCapability => "unsupported-capability",
            RefusalClass::OutOfGrant => "out-of-grant",
            RefusalClass::UnknownDependency => "unknown-dependency",
            RefusalClass::DuplicateRepository => "duplicate-repository",
            RefusalClass::IncompleteClosure => "incomplete-closure",
            RefusalClass::SnapshotMismatch => "snapshot-mismatch",
        }
    }
}

impl fmt::Display for RefusalClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One reason a plan was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanRefusal {
    /// The class.
    pub class: RefusalClass,
    /// What exactly.
    pub message: String,
}

impl fmt::Display for PlanRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.class, self.message)
    }
}

/// What the plan is judged against.
#[derive(Clone, Debug)]
pub struct PlanAuthorization {
    /// The snapshot the plan must have been made from.
    pub snapshot_id: String,
    /// The projects that were requested.
    pub projects: Vec<String>,
    /// The repository subset that was requested, if any.
    pub repositories: Option<Vec<String>>,
    /// The repositories the run may see. `None` grants the whole closure the
    /// plan computes (a developer materializing for themselves); a profile
    /// grant (WA4) narrows it, and a dependency outside it is a refusal, never
    /// a silently widened grant.
    pub granted_repositories: Option<BTreeSet<String>>,
    /// The capabilities the preparer grants.
    pub granted_capabilities: BTreeSet<String>,
    /// Where the plan will be materialized.
    pub destination: PathBuf,
}

/// Judge `plan`. Returns every refusal found, so a diagnostic lists them all;
/// an empty list means the plan may be materialized.
pub fn validate_plan(
    plan: &Plan,
    authorization: &PlanAuthorization,
) -> Result<(), Vec<PlanRefusal>> {
    let mut refusals = Vec::new();
    let mut refuse = |class: RefusalClass, message: String| {
        refusals.push(PlanRefusal { class, message });
    };

    if plan.snapshot_id != authorization.snapshot_id {
        refuse(
            RefusalClass::SnapshotMismatch,
            format!(
                "the plan is for snapshot {}, the authorized snapshot is {}",
                plan.snapshot_id, authorization.snapshot_id
            ),
        );
    }

    // Projects: the catalog must define every requested one, and the plan must
    // be for exactly the requested ones.
    let catalog: BTreeMap<&str, &crate::protocol::CatalogProject> =
        plan.catalog.iter().map(|project| (project.name.as_str(), project)).collect();
    let requested: BTreeSet<&str> = authorization.projects.iter().map(String::as_str).collect();
    for project in &requested {
        if !catalog.contains_key(project) {
            refuse(
                RefusalClass::UnknownProject,
                format!("project {project} is not in the catalog"),
            );
        }
    }
    for project in &plan.projects {
        if !requested.contains(project.as_str()) {
            refuse(
                RefusalClass::UnknownProject,
                format!("the plan is for project {project}, which was not requested"),
            );
        }
    }

    // Repository identities.
    let mut ids: BTreeSet<&str> = BTreeSet::new();
    for repo in &plan.repositories {
        if !ids.insert(repo.id.as_str()) {
            refuse(
                RefusalClass::DuplicateRepository,
                format!("repository {} appears more than once", repo.id),
            );
        }
    }

    // Paths, one at a time, then pairwise.
    let mut normalized: Vec<(&str, Vec<String>)> = Vec::new();
    for repo in &plan.repositories {
        match classify_path(&repo.path) {
            Ok(components) => normalized.push((repo.id.as_str(), components)),
            Err((class, why)) => refuse(
                class,
                format!("repository {} has path {:?}: {why}", repo.id, repo.path),
            ),
        }
    }
    for (index, (id, components)) in normalized.iter().enumerate() {
        for (other_id, other) in &normalized[index + 1..] {
            let (shorter, longer) = if components.len() <= other.len() {
                (components, other)
            } else {
                (other, components)
            };
            if longer.starts_with(shorter) {
                refuse(
                    RefusalClass::OverlappingRoots,
                    format!(
                        "repositories {id} ({}) and {other_id} ({}) overlap",
                        components.join("/"),
                        other.join("/")
                    ),
                );
            }
        }
    }

    // Dependencies, reasons and credentials stay inside the closure.
    for repo in &plan.repositories {
        for dependency in &repo.depends_on {
            if !ids.contains(dependency.as_str()) {
                refuse(
                    RefusalClass::UnknownDependency,
                    format!(
                        "repository {} depends on {dependency}, which is not in the closure",
                        repo.id
                    ),
                );
            }
        }
        if repo.reasons.is_empty() {
            refuse(
                RefusalClass::UnknownRepository,
                format!("repository {} has no reason to be in the closure", repo.id),
            );
        }
        for reason in &repo.reasons {
            match reason {
                ClosureReason::Project { project } => {
                    if !requested.contains(project.as_str())
                        || !catalog.contains_key(project.as_str())
                    {
                        refuse(
                            RefusalClass::UnknownProject,
                            format!(
                                "repository {} is attributed to project {project}, which is not a \
                                 requested project of the catalog",
                                repo.id
                            ),
                        );
                    }
                }
                ClosureReason::Selected => {
                    let selected = authorization
                        .repositories
                        .as_ref()
                        .is_some_and(|subset| subset.contains(&repo.id));
                    if !selected {
                        refuse(
                            RefusalClass::UnknownRepository,
                            format!(
                                "repository {} is marked selected but was not requested",
                                repo.id
                            ),
                        );
                    }
                }
                ClosureReason::Dependency { of } => {
                    let dependent = plan.repository(of);
                    if !dependent.is_some_and(|d| d.depends_on.contains(&repo.id)) {
                        refuse(
                            RefusalClass::UnknownDependency,
                            format!(
                                "repository {} is attributed as a dependency of {of}, which does not \
                                 depend on it in the closure",
                                repo.id
                            ),
                        );
                    }
                }
            }
        }
    }
    for credential in &plan.required_credentials {
        for id in &credential.repositories {
            if !ids.contains(id.as_str()) {
                refuse(
                    RefusalClass::UnknownRepository,
                    format!(
                        "credential {} is for repository {id}, which is not in the closure",
                        credential.reference
                    ),
                );
            }
        }
    }

    // What was asked for is there.
    if let Some(subset) = &authorization.repositories {
        for id in subset {
            if !ids.contains(id.as_str()) {
                refuse(
                    RefusalClass::UnknownRepository,
                    format!("requested repository {id} is not in the closure"),
                );
            }
        }
    } else {
        for project in &requested {
            if let Some(entry) = catalog.get(project) {
                for member in &entry.repositories {
                    if !ids.contains(member.as_str()) {
                        refuse(
                            RefusalClass::IncompleteClosure,
                            format!("member {member} of project {project} is not in the closure"),
                        );
                    }
                }
            }
        }
    }

    // Capabilities.
    for capability in &plan.required_capabilities {
        if !crate::capability::is_known(capability) {
            refuse(
                RefusalClass::UnsupportedCapability,
                format!("capability {capability} is not in the protocol's vocabulary"),
            );
        } else if !authorization.granted_capabilities.contains(capability) {
            refuse(
                RefusalClass::UnsupportedCapability,
                format!("capability {capability} is not granted by this preparer"),
            );
        }
    }

    // The repository grant.
    if let Some(grant) = &authorization.granted_repositories {
        for repo in &plan.repositories {
            if !grant.contains(&repo.id) {
                refuse(
                    RefusalClass::OutOfGrant,
                    format!(
                        "repository {} is in the closure but outside the repository grant; \
                         widening the grant is an explicit configuration change",
                        repo.id
                    ),
                );
            }
        }
    }

    // Symlinks at or below the destination.
    for message in symlinked_destination(&authorization.destination, &normalized) {
        refuse(RefusalClass::SymlinkedDestination, message);
    }

    if refusals.is_empty() {
        Ok(())
    } else {
        Err(refusals)
    }
}

/// Split a plan path into its components, or say why it is refused.
pub fn classify_path(path: &str) -> Result<Vec<String>, (RefusalClass, &'static str)> {
    if path.is_empty() {
        return Err((RefusalClass::InvalidPath, "the path is empty"));
    }
    if path.contains('\0') {
        return Err((RefusalClass::InvalidPath, "the path contains a NUL"));
    }
    // Absolute on any platform: a leading separator, or a drive or UNC prefix.
    let bytes = path.as_bytes();
    let drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    if path.starts_with('/') || path.starts_with('\\') || drive {
        return Err((RefusalClass::AbsolutePath, "the path is absolute"));
    }
    if path.contains('\\') {
        return Err((RefusalClass::InvalidPath, "the path contains a backslash"));
    }
    let mut components = Vec::new();
    for component in path.split('/') {
        match component {
            ".." => return Err((RefusalClass::PathTraversal, "the path has a '..' component")),
            "" => return Err((RefusalClass::InvalidPath, "the path has an empty component")),
            "." => return Err((RefusalClass::InvalidPath, "the path has a '.' component")),
            other if other.eq_ignore_ascii_case(".git") => {
                return Err((RefusalClass::InvalidPath, "the path has a '.git' component"));
            }
            other => components.push(other.to_string()),
        }
    }
    Ok(components)
}

/// Every symlink at the destination or on the way to a repository root below
/// it. Only existing entries are examined; the destination's own ancestors are
/// the caller's business (on macOS `/tmp` itself is a symlink).
fn symlinked_destination(destination: &Path, roots: &[(&str, Vec<String>)]) -> Vec<String> {
    let mut found = BTreeSet::new();
    let is_symlink = |path: &Path| {
        std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
    };
    if is_symlink(destination) {
        found.insert(format!(
            "the destination {} is a symbolic link",
            destination.display()
        ));
        return found.into_iter().collect();
    }
    for (id, components) in roots {
        let mut path = destination.to_path_buf();
        for component in components {
            path.push(component);
            if is_symlink(&path) {
                found.insert(format!(
                    "{} on the way to repository {id} is a symbolic link",
                    path.display()
                ));
                break;
            }
            if !path.exists() {
                break;
            }
        }
    }
    found.into_iter().collect()
}

/// Whether `path` names an absent destination or an empty directory that is
/// not a symbolic link. A non-empty destination is refused before any
/// materializer is invoked.
pub fn check_destination(path: &Path) -> Result<DestinationState, DestinationError> {
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(DestinationState::Absent),
        Err(error) => Err(DestinationError::Unreadable(
            path.to_path_buf(),
            error.to_string(),
        )),
        Ok(meta) if meta.file_type().is_symlink() => {
            Err(DestinationError::Symlink(path.to_path_buf()))
        }
        Ok(meta) if !meta.is_dir() => Err(DestinationError::NotADirectory(path.to_path_buf())),
        Ok(_) => {
            let mut entries = std::fs::read_dir(path).map_err(|error| {
                DestinationError::Unreadable(path.to_path_buf(), error.to_string())
            })?;
            if entries.next().is_some() {
                Err(DestinationError::NotEmpty(path.to_path_buf()))
            } else {
                Ok(DestinationState::EmptyDirectory)
            }
        }
    }
}

/// An acceptable destination.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DestinationState {
    /// Nothing is there.
    Absent,
    /// An empty directory is there.
    EmptyDirectory,
}

/// An unacceptable destination.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DestinationError {
    /// The destination exists and is not empty.
    #[error("the destination {0} exists and is not empty")]
    NotEmpty(PathBuf),
    /// The destination is a symbolic link.
    #[error("the destination {0} is a symbolic link")]
    Symlink(PathBuf),
    /// The destination exists and is not a directory.
    #[error("the destination {0} exists and is not a directory")]
    NotADirectory(PathBuf),
    /// The destination cannot be examined.
    #[error("the destination {0} cannot be examined: {1}")]
    Unreadable(PathBuf, String),
}
