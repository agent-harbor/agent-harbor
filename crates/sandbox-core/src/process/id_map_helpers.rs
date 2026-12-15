// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `newuidmap` and `newgidmap`: the setuid helpers through which the
//! launcher maps a sandbox's user namespace onto the caller's subordinate
//! ranges. They are found and executed by the rule of
//! [`super::trusted_helpers`].
//!
//! # The hazard (audit SEC-474, SEC-722)
//!
//! A launch that creates a user namespace without a map of its own
//! (`Sandbox::new`, `sbx-helper`, `ah agent fs`) maps it through these
//! helpers when `/etc/subuid` and `/etc/subgid` give the caller a range. The
//! launcher used to execute them by bare name, after the fork, on the host
//! and outside any sandbox, with its whole environment. So the first
//! `newuidmap` on its `PATH` ran as the user. One planted in a `PATH`
//! directory the agent can fill (`node_modules/.bin`, `~/.local/bin`, a dev
//! shell's `/nix/store` entry) ran instead of the system's.
//!
//! # The rule
//!
//! The launcher decides once, before the sandbox forks ([`plan`]):
//! - With no subordinate range for the caller in either file, it runs no
//!   helper. The parent writes the single-id identity map itself.
//! - Otherwise it looks both helpers up in fixed system directories only,
//!   never on `PATH`, and takes the first copy that root controls all the way
//!   and that is setuid root or has file capabilities
//!   ([`HelperSearch::setuid_helpers`]).
//! - If both are found, the parent executes them by those absolute paths,
//!   with `argv[0]` set to their name and the fixed environment
//!   ([`super::trusted_helpers::helper_command`]).
//! - If either has no such copy, the single-id map is used, as before.
//!   Debian and Ubuntu ship the helpers (`uidmap`) apart from the ranges
//!   `adduser` writes, so a range without the helpers is common. A copy
//!   without privilege could map nothing, so it counts as none.
//! - If either exists in a fixed directory only where something other than
//!   root controls it, the launch fails before the fork and names it.
//!   Nothing safe can map the ranges, and a planted helper deserves a
//!   refusal the user sees.
//!
//! See <https://man7.org/linux/man-pages/man1/newuidmap.1.html> and
//! <https://man7.org/linux/man-pages/man5/subuid.5.html>.

use std::path::PathBuf;

use tracing::debug;

use super::SubordinateRange;
use super::trusted_helpers::{Found, HelperSearch, display_paths, resolved_command};
use crate::Result;
use crate::error::Error;

/// The helper that writes `/proc/<pid>/uid_map` (shadow-utils).
const NEWUIDMAP: &str = "newuidmap";
/// The helper that writes `/proc/<pid>/gid_map` (shadow-utils).
const NEWGIDMAP: &str = "newgidmap";

/// The caller's subordinate ranges and the helpers that map them, resolved
/// before the fork.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IdMapHelpers {
    /// The caller's subordinate uid range (`/etc/subuid`).
    pub(crate) subuid: SubordinateRange,
    /// The caller's subordinate gid range (`/etc/subgid`).
    pub(crate) subgid: SubordinateRange,
    /// `newuidmap`'s absolute, symbolic-link free path.
    newuidmap: PathBuf,
    /// `newgidmap`'s absolute, symbolic-link free path.
    newgidmap: PathBuf,
}

impl IdMapHelpers {
    /// A command that executes the resolved `newuidmap` by its absolute path,
    /// with the fixed environment (see [`resolved_command`]).
    pub(crate) fn newuidmap(&self) -> Result<std::process::Command> {
        resolved_command(Some(&self.newuidmap), NEWUIDMAP)
    }

    /// A command that executes the resolved `newgidmap` by its absolute path,
    /// with the fixed environment (see [`resolved_command`]).
    pub(crate) fn newgidmap(&self) -> Result<std::process::Command> {
        resolved_command(Some(&self.newgidmap), NEWGIDMAP)
    }
}

/// Decide, before the sandbox forks, how the parent maps the sandbox's user
/// namespace when the launch names no map of its own (see the module
/// documentation). `Some` maps the ranges through the resolved helpers;
/// `None` writes the single-id identity map.
///
/// `subuid` and `subgid` are the caller's ranges, `None` when it has none.
/// In a launch, `search` is [`HelperSearch::setuid_helpers`].
///
/// # Errors
///
/// When the caller has both ranges and a helper exists in the searched
/// directories only where something other than root controls it. The error
/// names every refused candidate.
pub(crate) fn plan(
    subuid: Option<SubordinateRange>,
    subgid: Option<SubordinateRange>,
    search: &HelperSearch,
) -> Result<Option<IdMapHelpers>> {
    let (Some(subuid), Some(subgid)) = (subuid, subgid) else {
        debug!(
            "No subordinate uid and gid ranges for the caller: single-id map, no \
             newuidmap/newgidmap"
        );
        return Ok(None);
    };
    let mut refused = Vec::new();
    let mut find = |name: &str| match search.find(name) {
        Found::Helper(path) => Some(path),
        Found::Absent => None,
        Found::Refused(candidates) => {
            refused.extend(candidates);
            None
        }
    };
    let (newuidmap, newgidmap) = (find(NEWUIDMAP), find(NEWGIDMAP));
    if !refused.is_empty() {
        return Err(Error::Execution(format!(
            "cannot map the sandbox's user namespace onto your subordinate ranges \
             (/etc/subuid, /etc/subgid): newuidmap/newgidmap exist only where something \
             other than root controls them, or not as executable files ({}). Refusing to \
             run them (audit SEC-474, SEC-722): they would run as you, on the host, outside the \
             sandbox. They are looked for setuid root or with file capabilities, in {} \
             only, never on PATH",
            display_paths(&refused),
            search.dirs()
        )));
    }
    let (Some(newuidmap), Some(newgidmap)) = (newuidmap, newgidmap) else {
        debug!(
            "newuidmap/newgidmap are not installed setuid root or with file capabilities \
             (looked in {}): single-id map",
            search.dirs()
        );
        return Ok(None);
    };
    debug!(
        ?newuidmap,
        ?newgidmap,
        "Resolved newuidmap/newgidmap in fixed, root-controlled directories"
    );
    Ok(Some(IdMapHelpers {
        subuid,
        subgid,
        newuidmap,
        newgidmap,
    }))
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::*;
    use crate::process::trusted_helpers::HELPER_PATH;
    use crate::process::trusted_helpers::tests::Tree;

    fn range(start: u32) -> Option<SubordinateRange> {
        Some(SubordinateRange {
            start,
            count: 65536,
        })
    }

    /// Copies of both helpers, made with `file_mode`, in the tree's
    /// directory `rel`, made with `dir_mode`.
    fn install(tree: &Tree, rel: &str, dir_mode: u32, file_mode: u32) -> PathBuf {
        let dir = tree.dir(rel, dir_mode);
        for name in [NEWUIDMAP, NEWGIDMAP] {
            tree.file(&format!("{rel}/{name}"), file_mode);
        }
        dir
    }

    /// Copies without privilege (NixOS's system profile, `/nix/store`) are
    /// passed over for the setuid ones later in the list. Their commands run
    /// them by absolute path with the fixed environment.
    #[test]
    fn newuidmap_plan_takes_the_privileged_root_controlled_helpers() {
        let tree = Tree::new();
        let profile = install(&tree, "profile/bin", 0o755, 0o755);
        let wrappers = install(&tree, "wrappers/bin", 0o755, 0o4755);
        let helpers = plan(
            range(100_000),
            range(200_000),
            &tree.setuid_search(&[&profile, &wrappers]),
        )
        .expect("resolved")
        .expect("both helpers");
        assert_eq!(helpers.subuid, range(100_000).unwrap());
        assert_eq!(helpers.subgid, range(200_000).unwrap());
        for (command, name) in [
            (helpers.newuidmap().unwrap(), NEWUIDMAP),
            (helpers.newgidmap().unwrap(), NEWGIDMAP),
        ] {
            assert_eq!(command.get_program(), wrappers.join(name));
            let envs: Vec<_> = command.get_envs().collect();
            assert!(
                envs.contains(&(OsStr::new("PATH"), Some(OsStr::new(HELPER_PATH)))),
                "{envs:?}"
            );
            assert!(
                envs.contains(&(OsStr::new("LC_ALL"), Some(OsStr::new("C")))),
                "{envs:?}"
            );
        }
    }

    /// Helpers found only in a directory the agent can write fail the
    /// launch, naming them, even setuid. So does one usable helper whose
    /// partner exists only there.
    #[test]
    fn newuidmap_plan_refuses_helpers_where_root_does_not_control() {
        let tree = Tree::new();
        let planted = install(&tree, "agent-bin", 0o777, 0o4755);
        let message = plan(range(1), range(1), &tree.setuid_search(&[&planted]))
            .expect_err("refused")
            .to_string();
        for name in [NEWUIDMAP, NEWGIDMAP] {
            assert!(
                message.contains(&planted.join(name).display().to_string()),
                "{message}"
            );
        }
        assert!(message.contains("never on PATH"), "{message}");
        let system = tree.dir("bin", 0o755);
        tree.file(&format!("bin/{NEWUIDMAP}"), 0o4755);
        let message = plan(
            range(1),
            range(1),
            &tree.setuid_search(&[&planted, &system]),
        )
        .expect_err("refused")
        .to_string();
        assert!(
            message.contains(&planted.join(NEWGIDMAP).display().to_string()),
            "{message}"
        );
    }

    /// No helper installed, or none with privilege: the single-id map, as
    /// before. Only one of the two usable: the same, so the other is never
    /// run alone.
    #[test]
    fn newuidmap_plan_falls_back_without_privileged_helpers() {
        let tree = Tree::new();
        let system = tree.dir("bin", 0o755);
        let search = tree.setuid_search(&[&system]);
        assert_eq!(plan(range(1), range(1), &search).unwrap(), None);
        install(&tree, "bin", 0o755, 0o755);
        assert_eq!(plan(range(1), range(1), &search).unwrap(), None);
        tree.file(&format!("bin/{NEWUIDMAP}"), 0o4755);
        assert_eq!(plan(range(1), range(1), &search).unwrap(), None);
    }

    /// Without both subordinate ranges no helper runs, so none is looked up,
    /// and planted ones do not fail the launch.
    #[test]
    fn newuidmap_plan_needs_both_subordinate_ranges() {
        let tree = Tree::new();
        let planted = install(&tree, "agent-bin", 0o777, 0o4755);
        let search = tree.setuid_search(&[&planted]);
        assert_eq!(plan(None, range(1), &search).unwrap(), None);
        assert_eq!(plan(range(1), None, &search).unwrap(), None);
        assert_eq!(plan(None, None, &search).unwrap(), None);
    }
}
