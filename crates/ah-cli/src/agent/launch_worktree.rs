// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Git worktree a launch prepares for itself, removed on every exit of
//! the launch.
//!
//! `ah agent start` with an isolated working copy resolved to the Git
//! provider, and `ah sandbox` with `--fs-snapshots git`, each prepare a
//! worktree under the cache's `ah/git-worktrees` and are the only thing that
//! removes it: unlike a ZFS clone, a Git worktree has no owner-liveness
//! reaper (`specs/FS-Snapshots/Git-Based-Snapshots.md` § "Launch-owned
//! worktrees", `specs/Task-Resource-Management.md` § "Processes"). The path
//! that runs the agent or the sandboxed command removes the worktree itself
//! once the command ends, and reports a failed removal in its exit status.
//! [`GitWorktreeRemovedOnReturn`] is the safety net both launches arm as soon
//! as the worktree is prepared, for the paths that never reach that cleanup:
//! an error between the preparation and the command's exit returns from the
//! launch's `run` and drops the guard, which removes the worktree; a stop
//! signal that ends the process from another task finds the worktree
//! registered in [`LAUNCH_WORKTREE`], the process-wide slot the guard fills,
//! and removes it from there. `process::exit` and `exec` skip the guard, so a
//! path that ends that way removes the worktree explicitly first (or, for
//! `exec`, is not taken with a launch-owned worktree).

use super::launch_wait::{LAUNCH_WORKTREE, LaunchOwnedWorktree};
use ah_fs_snapshots::{PreparedWorkspace, SnapshotProviderKind};

/// Whether `workspace` is a Git worktree the launch prepared for itself (as
/// opposed to a reused branch worktree, `git:reuse:`, which outlives the
/// session, or a workspace of another provider).
pub(crate) fn is_launch_owned_git_worktree(workspace: &PreparedWorkspace) -> bool {
    workspace.provider == SnapshotProviderKind::Git
        && (workspace.cleanup_token.starts_with("git:worktree:")
            || workspace.cleanup_token.starts_with("git:branch:"))
}

/// Removes a Git worktree the launch prepared if it is still there when the
/// guard drops: the launch's `run` returned (an error after preparation)
/// without reaching the cleanup of the path that runs the command. A path
/// that already removed it leaves nothing to do ([`forget_removed_worktree`],
/// or the directory is gone); `process::exit` and `exec` skip the guard, and
/// those paths remove the worktree themselves (or, for `exec`, are not taken
/// with one). A stop signal before the command is spawned may end the
/// process from another task, where the guard cannot run either: arming the
/// guard registers the worktree for that path ([`LAUNCH_WORKTREE`]), and the
/// guard removes it through the same slot, so the two never remove it twice.
///
/// Armed for a workspace that is not a launch-owned Git worktree, the guard
/// registers nothing and does nothing when dropped.
pub(crate) struct GitWorktreeRemovedOnReturn {
    cleanup_token: Option<String>,
}

impl GitWorktreeRemovedOnReturn {
    /// Arm the guard for `workspace` (`None`: a launch without a workspace of
    /// its own), registering a launch-owned Git worktree for the stop path.
    pub(crate) fn new(workspace: Option<&PreparedWorkspace>) -> Self {
        let worktree = workspace.filter(|workspace| is_launch_owned_git_worktree(workspace)).map(
            |workspace| LaunchOwnedWorktree {
                cleanup_token: workspace.cleanup_token.clone(),
                path: workspace.exec_path.clone(),
            },
        );
        let cleanup_token = worktree.as_ref().map(|worktree| worktree.cleanup_token.clone());
        if let Some(worktree) = worktree {
            LAUNCH_WORKTREE.register(worktree);
        }
        Self { cleanup_token }
    }
}

impl Drop for GitWorktreeRemovedOnReturn {
    fn drop(&mut self) {
        if let Some(cleanup_token) = self.cleanup_token.take() {
            LAUNCH_WORKTREE.remove_registered(Some(&cleanup_token), "after an early return");
        }
    }
}

/// The launch's path that runs the command removed `workspace` itself: a
/// launch-owned Git worktree is taken out of the slot, so neither the guard
/// nor the stop path has anything left to do. Nothing for any other
/// workspace.
pub(crate) fn forget_removed_worktree(workspace: &PreparedWorkspace) {
    if is_launch_owned_git_worktree(workspace) {
        LAUNCH_WORKTREE.forget(&workspace.cleanup_token);
    }
}

#[cfg(test)]
mod tests {
    //! The guard against real worktrees of a scratch repository, made by the
    //! Git provider itself into a scratch cache: no mocks.

    use super::*;
    use ah_fs_snapshots::{FsSnapshotProvider, GitProvider, WorkingCopyMode};
    use ah_process_output::ReliableOutput;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    /// A scratch repository with one commit.
    fn scratch_repo(scratch: &Path) -> PathBuf {
        let repo = scratch.join("repo");
        std::fs::create_dir_all(&repo).expect("repo dir");
        for args in [
            vec!["init", "-q"],
            vec![
                "-c",
                "user.name=T",
                "-c",
                "user.email=test-user",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "x",
            ],
        ] {
            let status = Command::new("git").args(&args).current_dir(&repo).status().expect("git");
            assert!(status.success(), "git {args:?}");
        }
        repo
    }

    /// How many worktrees `repo` has registered (the main one counts).
    fn registered_worktrees(repo: &Path) -> usize {
        let listed = Command::new("git")
            .args(["worktree", "list", "--porcelain"])
            .current_dir(repo)
            .reliable_output()
            .expect("git worktree list");
        String::from_utf8_lossy(&listed.stdout)
            .lines()
            .filter(|line| line.starts_with("worktree "))
            .count()
    }

    /// A worktree the Git provider prepared for the launch (a `git:worktree:`
    /// token, under the cache the environment names) is removed when the
    /// guard drops, and the repository no longer registers it. The provider
    /// resolves the worktree's cache from the environment, so the test points
    /// it at a scratch cache for its duration.
    ///
    /// @tag fs-snapshots
    /// @tag unit
    /// @spec specs/FS-Snapshots/Git-Based-Snapshots.md#launch-owned-worktrees
    #[test]
    #[serial_test::serial(env)]
    fn a_launch_owned_git_worktree_is_removed_when_the_guard_drops() {
        let _env = crate::test_env::EnvSnapshot::take();
        let scratch = tempfile::tempdir().expect("scratch");
        let cache = scratch.path().join("cache");
        std::env::set_var("AH_CACHE_HOME", &cache);
        std::env::set_var("XDG_CACHE_HOME", &cache);
        let repo = scratch_repo(scratch.path());

        let workspace = GitProvider::new()
            .prepare_writable_workspace(&repo, WorkingCopyMode::Worktree)
            .expect("prepare a worktree");
        assert!(
            is_launch_owned_git_worktree(&workspace),
            "the provider's worktree is launch-owned: {workspace:?}"
        );
        assert!(workspace.exec_path.is_dir(), "{workspace:?}");
        assert_eq!(registered_worktrees(&repo), 2);

        drop(GitWorktreeRemovedOnReturn::new(Some(&workspace)));

        assert!(
            !workspace.exec_path.exists(),
            "the worktree is removed when the guard drops: {}",
            workspace.exec_path.display()
        );
        assert_eq!(
            registered_worktrees(&repo),
            1,
            "only the main worktree stays registered"
        );
        let left: Vec<_> = std::fs::read_dir(cache.join("ah").join("git-worktrees"))
            .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
            .unwrap_or_default();
        assert!(left.is_empty(), "nothing is left in the cache: {left:?}");
    }

    /// A reused branch worktree (`git:reuse:`) outlives the session, and a
    /// workspace of another provider is not the Git provider's to remove:
    /// the guard leaves both in place.
    ///
    /// @tag fs-snapshots
    /// @tag unit
    /// @spec specs/FS-Snapshots/Git-Based-Snapshots.md#launch-owned-worktrees
    #[test]
    #[serial_test::parallel(env)]
    fn a_reused_worktree_and_another_providers_workspace_are_left_alone() {
        let scratch = tempfile::tempdir().expect("scratch");
        let repo = scratch_repo(scratch.path());
        let reused = scratch.path().join("reused");
        let status = Command::new("git")
            .args(["worktree", "add", "-q", "--detach"])
            .arg(&reused)
            .arg("HEAD")
            .current_dir(&repo)
            .status()
            .expect("git worktree add");
        assert!(status.success());
        let other = scratch.path().join("other");
        std::fs::create_dir(&other).expect("other provider's workspace");

        for workspace in [
            PreparedWorkspace {
                exec_path: reused.clone(),
                working_copy: WorkingCopyMode::Worktree,
                provider: SnapshotProviderKind::Git,
                cleanup_token: format!("git:reuse:{}", reused.display()),
            },
            PreparedWorkspace {
                exec_path: other.clone(),
                working_copy: WorkingCopyMode::CowOverlay,
                provider: SnapshotProviderKind::Zfs,
                cleanup_token: "git:worktree:not-the-git-provider:main".to_string(),
            },
        ] {
            assert!(!is_launch_owned_git_worktree(&workspace), "{workspace:?}");
            drop(GitWorktreeRemovedOnReturn::new(Some(&workspace)));
            assert!(
                workspace.exec_path.is_dir(),
                "left in place: {}",
                workspace.exec_path.display()
            );
        }
        assert_eq!(
            registered_worktrees(&repo),
            2,
            "the reused worktree stays registered"
        );
        drop(GitWorktreeRemovedOnReturn::new(None));
    }
}
