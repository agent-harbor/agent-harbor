// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The repository a command run without `--repo` reads and writes repository
//! configuration for is the nearest version-control root at or above the
//! **process working directory** (`specs/Configuration.md` §"Repository
//! discovery"; `config_core::paths::discover_repo_root_from_cwd`, which is
//! `discover_repo_root` from the working directory).
//!
//! The working directory is process-wide state, like the environment, so the
//! test is `serial(env)`, lives in a test binary of its own, and puts the
//! working directory back when it ends, even on failure.

mod support;

use std::path::{Path, PathBuf};

use config_core::paths::{VCS_ROOT_MARKERS, discover_repo_root, discover_repo_root_from_cwd};
use support::logged;

/// Changes the process working directory, and restores the original on drop.
struct WorkingDirectory(PathBuf);

impl WorkingDirectory {
    fn enter(dir: &Path) -> Result<Self, String> {
        let original = std::env::current_dir().map_err(|error| format!("current_dir: {error}"))?;
        std::env::set_current_dir(dir).map_err(|error| format!("cd {}: {error}", dir.display()))?;
        Ok(Self(original))
    }
}

impl Drop for WorkingDirectory {
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.0);
    }
}

fn mkdir(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|error| format!("mkdir {}: {error}", dir.display()))
}

/// From a working directory nested in a repository, the repository is its
/// nearest version-control root, as the explicit walk from that directory
/// finds; from a working directory in no repository, there is none.
///
/// @tag config-core
/// @tag unit
/// @spec specs/Configuration.md#repository-discovery
#[test]
#[serial_test::serial(env)]
fn the_working_directory_resolves_to_its_nearest_version_control_root() {
    logged(
        "the_working_directory_resolves_to_its_nearest_version_control_root",
        |log| {
            let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
            // Canonical, so the expected root compares equal to the
            // canonicalized answer.
            let root = dunce::canonicalize(dir.path()).map_err(|error| error.to_string())?;
            let repo = root.join("project");
            let nested = repo.join("crates").join("thing").join("src");
            mkdir(&nested)?;
            mkdir(&repo.join(".git"))?;
            let outside = root.join("elsewhere").join("deeper");
            mkdir(&outside)?;

            {
                let _cwd = WorkingDirectory::enter(&nested)?;
                ensure_eq!(
                    log,
                    discover_repo_root_from_cwd(),
                    Some(repo.clone()),
                    "the repository of a working directory nested in it"
                );
                ensure_eq!(
                    log,
                    discover_repo_root_from_cwd(),
                    discover_repo_root(&nested),
                    "the same answer as the walk from that directory"
                );
            }

            // PREMISE: nothing at or above `outside` is a version-control root,
            // or the next assertion would hold or fail for an unrelated reason.
            for ancestor in outside.ancestors() {
                for marker in VCS_ROOT_MARKERS {
                    ensure!(
                        log,
                        !ancestor.join(marker).exists(),
                        "{} carries no {marker}",
                        ancestor.display()
                    );
                }
            }
            let _cwd = WorkingDirectory::enter(&outside)?;
            ensure_eq!(
                log,
                discover_repo_root_from_cwd(),
                None,
                "a working directory in no repository"
            );
            Ok(())
        },
    );
}
