// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `newuidmap` and `newgidmap`: the setuid helpers through which the
//! launcher maps a sandbox's user namespace onto the caller's subordinate
//! ranges. They are found and executed like the network helpers
//! ([`super::network_helpers`]).
//!
//! # The hazard (audit #474)
//!
//! A launch that creates a user namespace without a map of its own
//! (`Sandbox::new`, `sbx-helper`, `ah agent fs`) maps it through these
//! helpers when `/etc/subuid` and `/etc/subgid` give the caller a range. The
//! launcher used to execute them by bare name, after the fork, on the host
//! and outside any sandbox, with its whole environment. So the first
//! `newuidmap` on its `PATH` ran as the user. One planted in a writable
//! `PATH` directory (`node_modules/.bin`, `~/.local/bin`) ran instead of the
//! system's.
//!
//! # The rule
//!
//! The launcher decides once, before the sandbox forks ([`plan`]):
//! - With no subordinate range for the caller in either file, it runs no
//!   helper. The parent writes the single-id identity map itself.
//! - Otherwise it looks both helpers up through root-controlled entries
//!   only, by the network helpers' rule: the absolute entries of `PATH`,
//!   then NixOS's setuid wrappers and the system directories
//!   ([`HelperSearch::for_setuid_helpers`]).
//! - If both are found, the parent executes them by those absolute paths,
//!   with `argv[0]` set to their name and the fixed environment
//!   ([`helper_command`]).
//! - If either is installed nowhere it looked, the single-id map is used, as
//!   before. Debian and Ubuntu ship the helpers (`uidmap`) apart from the
//!   ranges `adduser` writes, so a range without the helpers is common.
//! - If either is found only where something other than root controls it,
//!   the launch fails before the fork and names what it skipped. Nothing
//!   safe can map the ranges, and a planted helper deserves a refusal the
//!   user sees.
//!
//! See <https://man7.org/linux/man-pages/man1/newuidmap.1.html> and
//! <https://man7.org/linux/man-pages/man5/subuid.5.html>.

use std::path::{Path, PathBuf};

use tracing::debug;

use super::SubordinateRange;
use super::network_helpers::{
    HelperSearch, SETUID_WRAPPER_DIR, SYSTEM_HELPER_DIRS, helper_command,
};
use crate::Result;
use crate::error::Error;

/// The helper that writes `/proc/<pid>/uid_map` (shadow-utils).
const NEWUIDMAP: &str = "newuidmap";
/// The helper that writes `/proc/<pid>/gid_map` (shadow-utils).
const NEWGIDMAP: &str = "newgidmap";

/// The caller's subordinate ranges and the helpers that map them, resolved
/// before the fork through root-controlled entries only.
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
    /// with the fixed environment (see [`helper_command`]).
    pub(crate) fn newuidmap(&self) -> Result<std::process::Command> {
        command(&self.newuidmap, NEWUIDMAP)
    }

    /// A command that executes the resolved `newgidmap` by its absolute path,
    /// with the fixed environment (see [`helper_command`]).
    pub(crate) fn newgidmap(&self) -> Result<std::process::Command> {
        command(&self.newgidmap, NEWGIDMAP)
    }
}

/// The command for the helper `name` at `path`, or the refusal for a path
/// that is not absolute, which [`plan`] never resolves.
fn command(path: &Path, name: &str) -> Result<std::process::Command> {
    helper_command(path, name).ok_or_else(|| {
        Error::Execution(format!(
            "refusing to run {name} from {}: not an absolute path",
            path.display()
        ))
    })
}

/// Decide, before the sandbox forks, how the parent maps the sandbox's user
/// namespace when the launch names no map of its own (see the module
/// documentation). `Some` maps the ranges through the resolved helpers;
/// `None` writes the single-id identity map.
///
/// `subuid` and `subgid` are the caller's ranges, `None` when it has none.
/// In a launch, `search` is [`HelperSearch::for_setuid_helpers`].
///
/// # Errors
///
/// When the caller has both ranges and a helper exists only where something
/// other than root controls it. The error names every skipped candidate.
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
    let mut skipped = Vec::new();
    let mut find = |name: &str| match search.find_program(name) {
        Ok(path) => Some(path),
        Err(candidates) => {
            skipped.extend(candidates);
            None
        }
    };
    let (newuidmap, newgidmap) = (find(NEWUIDMAP), find(NEWGIDMAP));
    if !skipped.is_empty() {
        return Err(Error::Execution(format!(
            "cannot map the sandbox's user namespace onto your subordinate ranges \
             (/etc/subuid, /etc/subgid): newuidmap/newgidmap exist only where something \
             other than root controls them ({}). Refusing to run them: they would run as \
             you, on the host, outside the sandbox. A root-controlled copy is looked for \
             in the absolute entries of PATH, then {}, {}",
            skipped
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", "),
            SETUID_WRAPPER_DIR,
            SYSTEM_HELPER_DIRS.join(", ")
        )));
    }
    let (Some(newuidmap), Some(newgidmap)) = (newuidmap, newgidmap) else {
        debug!(
            "newuidmap/newgidmap are not installed (looked in the absolute entries of PATH, \
             {SETUID_WRAPPER_DIR}, {}): single-id map",
            SYSTEM_HELPER_DIRS.join(", ")
        );
        return Ok(None);
    };
    debug!(
        ?newuidmap,
        ?newgidmap,
        "Resolved newuidmap/newgidmap through root-controlled entries"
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
    use crate::process::network_helpers::HELPER_PATH;
    use crate::process::network_helpers::tests::Tree;

    fn range(start: u32) -> Option<SubordinateRange> {
        Some(SubordinateRange {
            start,
            count: 65536,
        })
    }

    /// Fakes of both helpers in the tree's directory `rel`, made with `mode`.
    fn install(tree: &Tree, rel: &str, mode: u32) -> PathBuf {
        let dir = tree.dir(rel, mode);
        for name in [NEWUIDMAP, NEWGIDMAP] {
            tree.file(&format!("{rel}/{name}"), 0o755);
        }
        dir
    }

    /// Planted helpers first on `PATH` are skipped. The root-controlled ones
    /// later on it are resolved, and their commands run them by absolute path
    /// with the fixed environment.
    #[test]
    fn newuidmap_plan_skips_planted_helpers_for_root_controlled_ones() {
        let tree = Tree::new();
        let planted = install(&tree, "agent-bin", 0o777);
        let system = install(&tree, "bin", 0o755);
        let helpers = plan(
            range(100_000),
            range(200_000),
            &tree.search(&[&planted, &system]),
        )
        .expect("resolved")
        .expect("both helpers");
        assert_eq!(helpers.subuid, range(100_000).unwrap());
        assert_eq!(helpers.subgid, range(200_000).unwrap());
        for (command, name) in [
            (helpers.newuidmap().unwrap(), NEWUIDMAP),
            (helpers.newgidmap().unwrap(), NEWGIDMAP),
        ] {
            assert_eq!(command.get_program(), system.join(name));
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
    /// launch, naming them. So does one root-controlled helper whose partner
    /// exists only there.
    #[test]
    fn newuidmap_plan_refuses_helpers_found_only_where_root_does_not_control() {
        let tree = Tree::new();
        let planted = install(&tree, "agent-bin", 0o777);
        let message = plan(range(1), range(1), &tree.search(&[&planted]))
            .expect_err("refused")
            .to_string();
        for name in [NEWUIDMAP, NEWGIDMAP] {
            assert!(
                message.contains(&planted.join(name).display().to_string()),
                "{message}"
            );
        }
        let system = tree.dir("bin", 0o755);
        tree.file(&format!("bin/{NEWUIDMAP}"), 0o755);
        let message = plan(range(1), range(1), &tree.search(&[&planted, &system]))
            .expect_err("refused")
            .to_string();
        assert!(
            message.contains(&planted.join(NEWGIDMAP).display().to_string()),
            "{message}"
        );
    }

    /// No helper installed anywhere: the single-id map, as before. Only one
    /// of the two installed: the same, so the other is never run alone.
    #[test]
    fn newuidmap_plan_falls_back_when_the_helpers_are_not_installed() {
        let tree = Tree::new();
        let system = tree.dir("bin", 0o755);
        assert_eq!(
            plan(range(1), range(1), &tree.search(&[&system])).unwrap(),
            None
        );
        tree.file(&format!("bin/{NEWUIDMAP}"), 0o755);
        assert_eq!(
            plan(range(1), range(1), &tree.search(&[&system])).unwrap(),
            None
        );
    }

    /// Without both subordinate ranges no helper runs, so none is looked up,
    /// and planted ones do not fail the launch.
    #[test]
    fn newuidmap_plan_needs_both_subordinate_ranges() {
        let tree = Tree::new();
        let planted = install(&tree, "agent-bin", 0o777);
        let search = tree.search(&[&planted]);
        assert_eq!(plan(None, range(1), &search).unwrap(), None);
        assert_eq!(plan(range(1), None, &search).unwrap(), None);
        assert_eq!(plan(None, None, &search).unwrap(), None);
    }
}
