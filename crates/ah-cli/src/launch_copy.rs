// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The provider of the working copy a launch makes, or the launch's refusal
//! (`specs/AgentHarborFS/AgentHarborFS.md` § "Interpose Mode: Critical
//! Requirements", requirement 4).
//!
//! An AgentHarborFS interpose branch is seen only by programs bound to it, as
//! `ah branch exec` binds them. A launch binds its program to none, so it does
//! not make its working copy with that provider. The launchers make theirs
//! with `ah branch create` and say so with
//! [`ah_core::branch_ops::FOR_LAUNCH_OPTION`]; that command asks
//! [`provider_for_launch`] before it runs a hook or makes anything.

use std::path::Path;

use ah_fs_snapshots::WorkingCopyMode;

use crate::tui::FsSnapshotsType;

/// What a launch asks its working copy to be made with.
pub(crate) struct LaunchCopy<'a> {
    /// `--fs-snapshots`, or `auto`.
    pub(crate) asked: FsSnapshotsType,
    /// The configured provider and the name of the setting that holds it.
    pub(crate) configured: Option<(FsSnapshotsType, &'static str)>,
    pub(crate) working_copy: WorkingCopyMode,
    pub(crate) start: Start<'a>,
}

/// What the working copy starts from.
#[derive(Clone, Copy)]
pub(crate) enum Start<'a> {
    Folder,
    /// A snapshot, whose own provider makes the copy.
    Snapshot,
    /// The named snapshot of an interpose branch.
    InterposeSnapshot(&'a str),
}

/// The provider to make a launch's working copy with, and what to tell the
/// user when it is not the one the choice was expected to give.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct LaunchProvider {
    pub(crate) provider: FsSnapshotsType,
    pub(crate) notice: Option<String>,
}

/// Settle the provider of a launch's working copy on `os`
/// (`std::env::consts::OS`), or refuse the launch. `best` is the provider
/// `auto` finds for the folder and `fskit_unavailable` why FSKit cannot be
/// used; only macOS asks for them.
pub(crate) fn provider_for_launch(
    copy: &LaunchCopy<'_>,
    os: &str,
    best: impl FnOnce() -> Option<FsSnapshotsType>,
    fskit_unavailable: impl FnOnce() -> Option<String>,
) -> anyhow::Result<LaunchProvider> {
    let as_asked = Ok(LaunchProvider {
        provider: copy.asked,
        notice: None,
    });
    if copy.working_copy == WorkingCopyMode::InPlace {
        return as_asked;
    }
    if copy.asked == FsSnapshotsType::AgentHarborFsInterpose {
        return Err(refusal(
            "the provider `agentharborfs-interpose` was named",
            Instead::Provider,
        ));
    }
    // `auto` with `--working-copy worktree` takes Git, whatever is configured.
    if copy.asked == FsSnapshotsType::Auto && copy.working_copy != WorkingCopyMode::Worktree {
        if let Some((FsSnapshotsType::AgentHarborFsInterpose, setting)) = copy.configured {
            return Err(refusal(
                &format!("{setting} names the provider `agentharborfs-interpose`"),
                Instead::Provider,
            ));
        }
    }
    match copy.start {
        Start::InterposeSnapshot(id) => {
            return Err(refusal(
                &format!(
                    "the starting point `{id}` is a snapshot of an `agentharborfs-interpose` branch"
                ),
                Instead::StartingPoint,
            ));
        }
        Start::Snapshot => return as_asked,
        Start::Folder => {}
    }
    // On macOS AgentHarborFS chosen without a transport takes interpose when
    // FSKit is unavailable or fails; FSKit chosen by name does not.
    let named = copy.asked == FsSnapshotsType::AgentHarborFs;
    let automatic = copy.asked == FsSnapshotsType::Auto
        && copy.working_copy != WorkingCopyMode::Worktree
        && os == "macos"
        && best() == Some(FsSnapshotsType::AgentHarborFs);
    if os != "macos" || !(named || automatic) {
        return as_asked;
    }
    match fskit_unavailable() {
        None => Ok(LaunchProvider {
            provider: FsSnapshotsType::AgentHarborFsFskit,
            notice: None,
        }),
        Some(reason) if named => Err(refusal(
            &format!(
                "the provider `agentharborfs` was named and only its interpose transport is left \
                 here ({})",
                reason.trim_end_matches('.')
            ),
            Instead::OtherThanAgentHarborFs,
        )),
        Some(reason) => Ok(LaunchProvider {
            provider: FsSnapshotsType::Git,
            notice: Some(format!(
                "the agent works in a Git worktree, because AgentHarborFS cannot use FSKit here \
                 ({}). A worktree is a separate checkout, not a sandbox: the agent can still \
                 change files outside it.",
                reason.trim_end_matches('.')
            )),
        }),
    }
}

/// What a refused launch can use instead.
#[derive(Clone, Copy)]
pub(crate) enum Instead {
    /// Another provider: the refused one was named or configured.
    Provider,
    /// Another provider, where AgentHarborFS has only interpose.
    OtherThanAgentHarborFs,
    /// Another starting point: the snapshot's provider makes the copy.
    StartingPoint,
    /// Another folder: the launch would work inside the branch.
    Folder,
}

/// The refusal of a launch for `reason`, with what to use `instead`.
pub(crate) fn refusal(reason: &str, instead: Instead) -> anyhow::Error {
    let instead = match instead {
        Instead::Provider => {
            "Name another provider, for example `--fs-snapshots agentharborfs` (on macOS it needs \
             FSKit) or `--fs-snapshots git`, or work in the folder itself with `--working-copy \
             in-place` (the ACP access point: `--fs-snapshots disable`)."
        }
        Instead::OtherThanAgentHarborFs => {
            "Name another provider, for example `--fs-snapshots git`, or work in the folder itself \
             with `--working-copy in-place` (the ACP access point: `--fs-snapshots disable`)."
        }
        Instead::StartingPoint => {
            "Name a starting point that another provider made (one of a server: set its \
             `fs-snapshots` to another provider and prepare the starting point again), or launch \
             without one."
        }
        Instead::Folder => "Launch from the folder the branch was made of.",
    };
    anyhow::anyhow!(
        "refusing to launch: {reason}, and a launch cannot bind its program to an AgentHarborFS \
         interpose branch.\n\
         {instead} To work in an interpose branch, make one with `ah branch create --working-copy \
         cow-overlay --fs-snapshots agentharborfs-interpose` and start the agent in it with `ah \
         branch exec <branch> -- ah <agent>`."
    )
}

/// The `--fs-snapshots` selector a sandbox goes on with once its working copy
/// is made through `transport`. The selector decides where the command starts
/// and what it is bound to: on an interpose branch only the name of that
/// transport binds it, and on an FSKit mount `agentharborfs` would start it as
/// if the branch were interpose.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn selector_made_through(
    selector: FsSnapshotsType,
    transport: Option<&str>,
) -> FsSnapshotsType {
    match (selector, transport) {
        (_, Some("interpose")) => FsSnapshotsType::AgentHarborFsInterpose,
        (FsSnapshotsType::AgentHarborFs, Some("fskit")) => FsSnapshotsType::AgentHarborFsFskit,
        _ => selector,
    }
}

/// The configured provider with the setting that holds it, for
/// [`LaunchCopy::configured`].
pub(crate) fn configured_provider() -> Option<(FsSnapshotsType, &'static str)> {
    let provider = crate::continuous_snapshots::configured_fs_snapshots()?;
    let variable = std::env::var("AH_FS_SNAPSHOTS").ok();
    let from_variable =
        variable.as_deref().and_then(crate::continuous_snapshots::parse_selector) == Some(provider);
    let setting = if from_variable {
        "the variable AH_FS_SNAPSHOTS"
    } else {
        "the configuration key `fs-snapshots`"
    };
    Some((provider, setting))
}

/// Whether `path` lies in the directory where the AgentHarborFS daemon shows
/// its interpose branches (`<store>/branch-view/branches/<id>`), by its name
/// or behind its symbolic links. A program that works there is bound to
/// nothing.
pub(crate) fn is_in_daemon_branch_view(path: &Path) -> bool {
    let named = |path: &Path| {
        let names: Vec<_> = path.components().map(|component| component.as_os_str()).collect();
        names
            .windows(3)
            .any(|window| window[0] == "branch-view" && window[1] == "branches")
    };
    named(path) || dunce::canonicalize(path).is_ok_and(|path| named(&path))
}

/// The refusal of a launch in `folder`, which [`is_in_daemon_branch_view`].
pub(crate) fn branch_view_refusal(folder: &Path) -> anyhow::Error {
    refusal(
        &format!(
            "{} is where the AgentHarborFS daemon keeps an interpose branch",
            folder.display()
        ),
        Instead::Folder,
    )
}

/// Refuse a program whose interpose branch is not shown at `workspace` by a
/// mount or a device map (`mounted`) while the interpose `library`, which
/// alone would then keep the program's writes in the branch, is absent.
pub(crate) fn refuse_without_library(
    mounted: bool,
    library: Option<&Path>,
    workspace: &Path,
) -> anyhow::Result<()> {
    if mounted || library.is_some() {
        return Ok(());
    }
    anyhow::bail!(
        "refusing to start the program on an AgentHarborFS interpose branch of {}: the \
         AgentHarborFS interpose library was not found.\n\
         Install it (from a source checkout: `cargo build -p agentharborfs-interpose-shim`), name \
         its path in AGENTHARBORFS_INTERPOSE_SHIM_PATH, or name another provider, for example \
         `--fs-snapshots git`.",
        workspace.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use FsSnapshotsType::{AgentHarborFs, AgentHarborFsFskit, AgentHarborFsInterpose, Auto, Git};

    fn copy(asked: FsSnapshotsType) -> LaunchCopy<'static> {
        LaunchCopy {
            asked,
            configured: None,
            working_copy: WorkingCopyMode::Isolated,
            start: Start::Folder,
        }
    }

    /// The outcome on a macOS host whose `auto` finds AgentHarborFS.
    fn on_macos(
        copy: &LaunchCopy<'_>,
        fskit_unavailable: Option<&str>,
    ) -> anyhow::Result<LaunchProvider> {
        provider_for_launch(
            copy,
            "macos",
            || Some(AgentHarborFs),
            || fskit_unavailable.map(str::to_string),
        )
    }

    fn on_linux(copy: &LaunchCopy<'_>) -> anyhow::Result<LaunchProvider> {
        provider_for_launch(
            copy,
            "linux",
            || panic!("Linux does not ask"),
            || panic!("Linux does not ask"),
        )
    }

    fn assert_refused(outcome: anyhow::Result<LaunchProvider>, reason: &str, instead: &str) {
        let error = outcome.expect_err(reason).to_string();
        for named in [reason, instead, "ah branch exec"] {
            assert!(error.contains(named), "says {named:?}: {error}");
        }
        for useless in ["--fs-snapshots agentharborfs`", "--working-copy in-place"] {
            assert!(
                instead == NAME_ANOTHER || !error.contains(useless) || instead == NAME_GIT,
                "does not advise {useless:?}: {error}"
            );
        }
        assert!(
            instead != NAME_GIT || !error.contains("--fs-snapshots agentharborfs`"),
            "does not advise the refused provider: {error}"
        );
    }

    const NAME_ANOTHER: &str = "for example `--fs-snapshots agentharborfs`";
    const NAME_GIT: &str = "for example `--fs-snapshots git`";

    #[test]
    fn a_launch_that_names_interpose_is_refused() {
        for working_copy in [
            WorkingCopyMode::Isolated,
            WorkingCopyMode::CowOverlay,
            WorkingCopyMode::Worktree,
        ] {
            let copy = LaunchCopy {
                working_copy,
                ..copy(AgentHarborFsInterpose)
            };
            for outcome in [on_linux(&copy), on_macos(&copy, None)] {
                assert_refused(outcome, "`agentharborfs-interpose` was named", NAME_ANOTHER);
            }
        }
    }

    #[test]
    fn a_configured_interpose_is_refused_by_the_name_of_its_setting() {
        let setting = "the variable AH_FS_SNAPSHOTS";
        let configured = |asked, working_copy| LaunchCopy {
            configured: Some((AgentHarborFsInterpose, setting)),
            working_copy,
            ..copy(asked)
        };
        assert_refused(
            on_linux(&configured(Auto, WorkingCopyMode::Isolated)),
            setting,
            NAME_ANOTHER,
        );
        // A provider the launch names, and a worktree, are not the
        // configured provider's.
        for (asked, working_copy) in [
            (Git, WorkingCopyMode::Isolated),
            (Auto, WorkingCopyMode::Worktree),
        ] {
            let settled = on_linux(&configured(asked, working_copy)).expect("goes on");
            assert_eq!(settled.provider, asked);
        }
    }

    #[test]
    fn a_launch_from_an_interpose_snapshot_is_refused_by_the_snapshot() {
        let from = |start| LaunchCopy {
            start,
            ..copy(Auto)
        };
        assert_refused(
            on_linux(&from(Start::InterposeSnapshot("sp-7"))),
            "starting point `sp-7`",
            "Name a starting point that another provider made",
        );
        assert_eq!(on_linux(&from(Start::Snapshot)).unwrap().provider, Auto);
    }

    #[test]
    fn a_launch_in_place_makes_no_copy_and_goes_on() {
        let copy = LaunchCopy {
            working_copy: WorkingCopyMode::InPlace,
            start: Start::InterposeSnapshot("sp-7"),
            ..copy(AgentHarborFsInterpose)
        };
        assert!(on_linux(&copy).is_ok());
    }

    #[test]
    fn other_providers_are_taken_as_asked() {
        for asked in [Auto, AgentHarborFs, Git, FsSnapshotsType::Zfs] {
            let settled = on_linux(&copy(asked)).expect("goes on");
            assert_eq!((settled.provider, settled.notice), (asked, None));
        }
        assert_eq!(on_macos(&copy(Git), Some("none")).unwrap().provider, Git);
    }

    #[test]
    fn macos_takes_fskit_by_name_so_that_nothing_falls_back_to_interpose() {
        for asked in [Auto, AgentHarborFs] {
            let settled = on_macos(&copy(asked), None).expect("FSKit is there");
            assert_eq!(
                (settled.provider, settled.notice),
                (AgentHarborFsFskit, None),
                "{asked:?}"
            );
        }
    }

    #[test]
    fn macos_without_fskit_refuses_the_named_provider() {
        assert_refused(
            on_macos(&copy(AgentHarborFs), Some("macOS 14 has none.")),
            "only its interpose transport is left here (macOS 14 has none)",
            NAME_GIT,
        );
    }

    #[test]
    fn macos_without_fskit_takes_a_worktree_for_auto_and_says_so() {
        let settled = on_macos(&copy(Auto), Some("macOS 14 has none.")).expect("goes on");
        assert_eq!(settled.provider, Git);
        let notice = settled.notice.expect("the change of provider is said");
        for named in ["Git worktree", "macOS 14 has none", "not a sandbox"] {
            assert!(notice.contains(named), "says {named:?}: {notice}");
        }
    }

    #[test]
    fn a_sandbox_on_an_interpose_branch_goes_on_as_if_it_was_named() {
        for selector in [Auto, AgentHarborFs, AgentHarborFsInterpose] {
            assert_eq!(
                selector_made_through(selector, Some("interpose")),
                AgentHarborFsInterpose
            );
        }
        assert_eq!(
            selector_made_through(AgentHarborFs, Some("fskit")),
            AgentHarborFsFskit,
            "an FSKit mount is no interpose branch"
        );
        for transport in [Some("fskit"), None] {
            assert_eq!(
                selector_made_through(Auto, transport),
                Auto,
                "{transport:?}"
            );
        }
    }

    #[test]
    fn a_program_neither_mounted_nor_redirected_is_refused() {
        let workspace = Path::new("/work/project");
        let error = refuse_without_library(false, None, workspace)
            .expect_err("no mount and no library")
            .to_string();
        for named in [
            "/work/project",
            "library was not found",
            "--fs-snapshots git",
        ] {
            assert!(error.contains(named), "says {named:?}: {error}");
        }
        assert!(refuse_without_library(true, None, workspace).is_ok());
        assert!(refuse_without_library(false, Some(Path::new("/lib/shim")), workspace).is_ok());
    }

    #[test]
    fn only_a_directory_of_the_daemons_branch_view_counts_as_one() {
        for inside in [
            "/run/rt/backstore-1/branch-view/branches/7c0a",
            "/run/rt/backstore-1/branch-view/branches/7c0a/src",
        ] {
            assert!(is_in_daemon_branch_view(Path::new(inside)), "{inside}");
        }
        for outside in [
            "/work/project",
            "/run/user/1000/agentharborfs/branches/7c0a",
            "/work/branch-view/branches",
            "/work/branch-view/src/branches/x",
        ] {
            assert!(!is_in_daemon_branch_view(Path::new(outside)), "{outside}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_into_the_daemons_branch_view_counts_as_one() {
        let dir = tempfile::tempdir().unwrap();
        let branch = dir.path().join("branch-view/branches/7c0a");
        std::fs::create_dir_all(&branch).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&branch, &link).unwrap();
        assert!(is_in_daemon_branch_view(&link));
    }
}
