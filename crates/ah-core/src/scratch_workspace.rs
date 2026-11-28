// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The scratch workspace of a task that names no repository and no working
//! directory (Self-Hosted-Fleet M14, `specs/Self-Hosted-Fleet.md` §3.8).
//!
//! A task created without a repository (the WebUI's "no repository" choice, a
//! REST client that sends neither `repo.url` nor `workspacePath`) used to be
//! given the placeholder `/tmp/workspace`, which does not exist, so its agent
//! never started. It now gets a directory of its own, created before the
//! agent starts: `<scratch root>/<id>`, where the root is
//! `AH_SCRATCH_WORKSPACES_DIR`, else `AH_HOME/scratch-workspaces`, else
//! `<data_dir>/agent-harbor/scratch-workspaces` (the order the recordings root
//! uses, [`crate::session_report_file::session_recordings_root`]). The
//! directory is owner-only (`0700`) and is kept after the session ends: it is
//! the only copy of whatever the agent wrote there.
//!
//! The REST server creates one for a task it runs itself, and an enrolled
//! executor for a placed session the hub sends no working directory for; both
//! call [`create_scratch_workspace`].

use std::path::{Component, Path, PathBuf};

/// The environment variable that overrides the scratch workspaces root.
pub const SCRATCH_WORKSPACES_DIR_ENV: &str = "AH_SCRATCH_WORKSPACES_DIR";

/// The root every scratch workspace is created under (see the module docs).
#[must_use]
pub fn scratch_workspaces_root() -> PathBuf {
    crate::session_report_file::data_subdirectory(SCRATCH_WORKSPACES_DIR_ENV, "scratch-workspaces")
}

/// Create the scratch workspace `<root>/<id>` and return its path.
///
/// `id` (a task or session id) must be one plain path component, so it can
/// never name a directory outside `root`. The root is created as needed; the
/// workspace itself is created owner-only. An existing directory of that name
/// is reused (a retried start of the same task), but a symbolic link or a
/// non-directory in its place is refused rather than followed.
pub fn create_scratch_workspace(root: &Path, id: &str) -> std::io::Result<PathBuf> {
    let mut components = Path::new(id).components();
    let single = matches!(
        (components.next(), components.next()),
        (Some(Component::Normal(_)), None)
    );
    if !single || id.contains(['/', '\\', '\0']) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("'{id}' is not a single path component"),
        ));
    }
    std::fs::create_dir_all(root)?;
    let path = root.join(id);
    let created = {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            std::fs::DirBuilder::new().mode(0o700).create(&path)
        }
        #[cfg(not(unix))]
        {
            std::fs::create_dir(&path)
        }
    };
    match created {
        Ok(()) => Ok(path),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let metadata = std::fs::symlink_metadata(&path)?;
            if metadata.is_dir() {
                Ok(path)
            } else {
                Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    format!(
                        "{} exists and is not a directory; refusing to use it as a scratch \
                         workspace",
                        path.display()
                    ),
                ))
            }
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scratch_workspace_is_created_owner_only_and_reused() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("scratch");
        let path = create_scratch_workspace(&root, "task-1").expect("create");
        assert_eq!(path, root.join("task-1"));
        assert!(path.is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).expect("metadata").permissions().mode();
            assert_eq!(mode & 0o777, 0o700, "owner-only: {mode:o}");
        }
        std::fs::write(path.join("kept"), "x").expect("write");
        let again = create_scratch_workspace(&root, "task-1").expect("reuse");
        assert_eq!(again, path);
        assert!(
            again.join("kept").exists(),
            "a retried start keeps what is there"
        );
    }

    #[test]
    fn ids_that_are_not_one_component_are_refused() {
        let tmp = tempfile::tempdir().expect("tempdir");
        for id in ["", ".", "..", "../x", "a/b", "/abs", "a\\b"] {
            assert!(
                create_scratch_workspace(tmp.path(), id).is_err(),
                "{id:?} must be refused"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_in_place_of_the_workspace_is_refused() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let outside = tmp.path().join("outside");
        std::fs::create_dir(&outside).expect("outside");
        std::fs::create_dir(tmp.path().join("root")).expect("root");
        std::os::unix::fs::symlink(&outside, tmp.path().join("root").join("t")).expect("link");
        assert!(create_scratch_workspace(&tmp.path().join("root"), "t").is_err());
    }
}
