// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Git layouts a baseline may have, and the shared object stores each
//! layout borrows (`specs/Workspace-Repositories.md` § "Git metadata").
//!
//! Supported, per repository:
//!
//! - **Alternates**: a real `.git` directory whose
//!   `objects/info/alternates` lists *absolute* object directories in a clones
//!   cache (Reprobuild's layout). The cache bare that owns each object
//!   directory is the repository's clones-cache directory.
//! - **Legacy `.repo/`**: `.git` is a symlink into
//!   `<workspace>/.repo/projects/<name>.git` (the retired `repo` tool), whose
//!   `objects` usually links into `.repo/project-objects/<name>.git`.
//! - **Self-contained**: a real `.git` directory without alternates, as the
//!   plain Git materializer produces it. It borrows nothing.
//!
//! Everything else is refused, never repaired: a `.git` *file* (a worktree or
//! submodule link to a Git directory elsewhere), a relative alternates entry,
//! a `.git` symlink that leaves `.repo/projects/`, and on a hosted executor an
//! alternates entry outside the tenant's clones cache.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::SessionSubsetError;

/// How one repository's Git metadata is laid out.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum RepositoryLayout {
    /// Absolute alternates into a clones cache.
    Alternates {
        /// The cache bares (each the parent of an alternates object
        /// directory), canonical.
        cache_dirs: Vec<PathBuf>,
    },
    /// `.git` links into the workspace's `.repo/projects/`.
    LegacyRepo {
        /// `.repo/projects/<name>.git`, relative to the workspace root.
        project_dir: PathBuf,
        /// `.repo/project-objects/<name>.git`, relative to the workspace
        /// root, when the project's objects live there.
        objects_dir: Option<PathBuf>,
    },
    /// A `.git` directory that borrows nothing.
    SelfContained,
}

impl RepositoryLayout {
    /// The shared Git stores this repository reads from outside its own
    /// working tree: absolute cache bares, or `.repo/` directories relative to
    /// the workspace root.
    pub fn shared_store_paths(&self, workspace_root: &Path) -> Vec<PathBuf> {
        match self {
            Self::Alternates { cache_dirs } => cache_dirs.clone(),
            Self::LegacyRepo {
                project_dir,
                objects_dir,
            } => std::iter::once(project_dir)
                .chain(objects_dir.iter())
                .map(|relative| workspace_root.join(relative))
                .collect(),
            Self::SelfContained => Vec::new(),
        }
    }
}

/// Classify the repository at `workspace_root/relative`. `tenant_cache`, when
/// given (a hosted executor), is the only directory alternates may point into.
pub fn classify_repository(
    workspace_root: &Path,
    relative: &Path,
    tenant_cache: Option<&Path>,
) -> Result<RepositoryLayout, SessionSubsetError> {
    let repo = workspace_root.join(relative);
    let dot_git = repo.join(".git");
    let refuse = |reason: String| SessionSubsetError::UnsupportedLayout {
        repository: relative.display().to_string(),
        reason,
    };
    let metadata = std::fs::symlink_metadata(&dot_git)
        .map_err(|error| refuse(format!("{} is not a Git checkout: {error}", repo.display())))?;

    if metadata.file_type().is_symlink() {
        let root = canonical(workspace_root)?;
        let projects = root.join(".repo").join("projects");
        let target = std::fs::canonicalize(&dot_git)
            .map_err(|error| refuse(format!(".git is a dangling symlink: {error}")))?;
        let project_dir = target.strip_prefix(&root).map(Path::to_path_buf).ok().filter(|_| {
            target.starts_with(&projects) && target.parent() == Some(projects.as_path())
        });
        let Some(project_dir) = project_dir else {
            return Err(refuse(format!(
                ".git links to {}, which is not a project of this workspace's .repo/projects",
                target.display()
            )));
        };
        // The project's object store, when it is a link into
        // `.repo/project-objects/` (as the repo tool lays it out).
        let objects_dir = std::fs::canonicalize(target.join("objects"))
            .ok()
            .and_then(|objects| objects.parent().map(Path::to_path_buf))
            .filter(|store| store.starts_with(root.join(".repo").join("project-objects")))
            .and_then(|store| store.strip_prefix(&root).map(Path::to_path_buf).ok());
        return Ok(RepositoryLayout::LegacyRepo {
            project_dir,
            objects_dir,
        });
    }
    if !metadata.is_dir() {
        return Err(refuse(
            ".git is a file (a worktree or submodule link to a Git directory elsewhere)"
                .to_string(),
        ));
    }

    let alternates = dot_git.join("objects").join("info").join("alternates");
    let text = match std::fs::read_to_string(&alternates) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(RepositoryLayout::SelfContained);
        }
        Err(error) => return Err(refuse(format!("cannot read alternates: {error}"))),
    };
    // A tenant cache that does not exist yet contains nothing: every entry
    // is then outside it and refused below.
    let tenant_cache = tenant_cache
        .map(|cache| std::fs::canonicalize(cache).unwrap_or_else(|_| cache.to_path_buf()));
    let mut cache_dirs = BTreeSet::new();
    // gitrepository-layout(5): one object directory per line; `#` starts a
    // comment. https://git-scm.com/docs/gitrepository-layout
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let objects = Path::new(line);
        if !objects.is_absolute() {
            return Err(refuse(format!("alternates entry {line} is relative")));
        }
        let objects = std::fs::canonicalize(objects)
            .map_err(|error| refuse(format!("alternates entry {line} is unusable: {error}")))?;
        let Some(bare) = objects.parent().map(Path::to_path_buf) else {
            return Err(refuse(format!("alternates entry {line} has no cache bare")));
        };
        if let Some(cache) = &tenant_cache {
            if !bare.starts_with(cache) {
                return Err(refuse(format!(
                    "alternates entry {line} is outside the tenant's clones cache {}",
                    cache.display()
                )));
            }
        }
        cache_dirs.insert(bare);
    }
    if cache_dirs.is_empty() {
        return Ok(RepositoryLayout::SelfContained);
    }
    Ok(RepositoryLayout::Alternates {
        cache_dirs: cache_dirs.into_iter().collect(),
    })
}

/// `path`, canonical.
pub(crate) fn canonical(path: &Path) -> Result<PathBuf, SessionSubsetError> {
    std::fs::canonicalize(path).map_err(|error| SessionSubsetError::Io {
        context: format!("canonicalize {}", path.display()),
        error: error.to_string(),
    })
}

/// The per-tenant clones cache of a hosted executor
/// (`specs/Workspace-Repositories.md`: "The executor's clones cache is per
/// tenant, so even a readable cache never spans tenants").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TenantClonesCache {
    root: PathBuf,
}

impl TenantClonesCache {
    /// The executor's cache root; each tenant gets a directory below it.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The tenant's own cache directory. The tenant id is one path
    /// component; anything else is refused.
    pub fn dir_for(&self, tenant: &str) -> Result<PathBuf, SessionSubsetError> {
        let valid = !tenant.is_empty()
            && tenant
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            && tenant != "."
            && tenant != "..";
        if !valid {
            return Err(SessionSubsetError::InvalidRequest(format!(
                "{tenant:?} is not a tenant id that names a cache directory"
            )));
        }
        Ok(self.root.join(tenant))
    }
}
