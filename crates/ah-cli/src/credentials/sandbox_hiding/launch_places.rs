// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The places a sandboxed launch names, checked before it copies its workspace
//! or starts its command (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.2).
//!
//! A sandbox covers what it hides at the path where it lies. Two kinds of
//! launch do not fit that, and both are refused here:
//!
//! - one that works in a credential folder, or is given one: its command would
//!   find the empty folder that covers it;
//! - one whose workspace holds hidden places while a snapshot provider makes a
//!   copy of the workspace that the sandbox also shows at the copy's own path,
//!   where nothing covers them.
//!
//! The launcher itself refuses the first kind again
//! (`sandbox_core::process::credential_folders`), for every caller.

use std::path::{Path, PathBuf};

use ah_config_types::sandbox::SandboxConfig;
use ah_domain_types::agent_harbor_state::{
    StatePlatform, daemon_database_dir, linux_state_roots_to_hide,
};
use ah_fs_snapshots::SnapshotProviderKind;
use anyhow::{Context as _, Result};
use sandbox_core::process::credential_folders::{
    credential_folder_around, credential_folders, credential_homes,
};

use super::{SandboxHiding, hidden_login_paths, resolve_named_path, resolve_own_place};
use crate::branch_context::{BranchView, inherited_branch_view};
use crate::tui::FsSnapshotsType;

/// Check an `ah sandbox` launch that works in `working_dir`, before `provider`
/// copies `source`, the workspace around it. `named` is what the user named on
/// the command line ([`hidden_login_paths`]).
///
/// # Errors
///
/// When the launch is refused, naming the folder, or when a place cannot be
/// resolved.
pub(crate) fn check_command(
    working_dir: &Path,
    source: &Path,
    config: &SandboxConfig,
    named: &[PathBuf],
    provider: FsSnapshotsType,
) -> Result<()> {
    let granted: Vec<PathBuf> =
        config.rw_paths.iter().chain(&config.overlay_paths).map(PathBuf::from).collect();
    refuse_credential_folders(&[working_dir], &granted)?;
    // The logins are looked for again when the sandbox is built, which then
    // hides them. Here only the refusal counts.
    hidden_login_paths(working_dir, &granted, named)?;

    let working_dir = resolve_named_path(working_dir)?;
    let entered = inherited_branch_view().filter(|view| {
        let visible = view.visible_path();
        let resolved = resolve_named_path(visible);
        working_dir.starts_with(resolved.as_deref().unwrap_or(visible))
    });
    if let Some(view) = entered {
        return check_entered_view(&view);
    }
    match provider {
        FsSnapshotsType::Disable => Ok(()),
        FsSnapshotsType::Zfs if hides_its_copy(&SnapshotProviderKind::Zfs) => Ok(()),
        FsSnapshotsType::Auto => {
            // A workspace that cannot be judged is refused whatever the
            // provider; only a refusal may be lifted by a provider whose copy
            // the sandbox hides.
            let Some(refusal) = copy_refusal(source)? else {
                return Ok(());
            };
            // Few workspaces come this far, so the probe, which can be slow,
            // is made a second time only for them.
            let probed = ah_fs_snapshots::probe_all_providers(source)?;
            match ah_fs_snapshots::select_best_provider_index(&probed) {
                Some(best) if !hides_its_copy(&probed[best].kind) => Err(refusal),
                _ => Ok(()),
            }
        }
        _ => refuse_copy(source),
    }
}

/// Whether `ah sandbox` shows the copy that a provider of `kind` makes only
/// where the covers lie. A ZFS clone is bound over the mount point of the
/// dataset it was made of, where the covers are made, and at its own path, in
/// [`ah_domain_types::ZFS_CLONE_MOUNT_ROOT`], every sandbox covers it whole,
/// whatever `/tmp` it has (`sandbox_core::ProcessManager::with_snapshot_copy_root`).
/// The copies of the other providers lie at places that stay visible.
fn hides_its_copy(kind: &SnapshotProviderKind) -> bool {
    matches!(kind, SnapshotProviderKind::Zfs)
}

/// Check a launch in a branch that another command made and this process
/// entered. A branch that is seen at its source's path stays visible at the
/// provider's path as well (`crate::branch_context::provider_path_to_keep_visible`),
/// so its source is judged as a workspace about to be copied. One that is used
/// at the provider's path is the workspace itself.
///
/// # Errors
///
/// Those of [`refuse_copy`].
pub(crate) fn check_entered_view(view: &BranchView) -> Result<()> {
    match view {
        BranchView::AtProviderPath(_) => Ok(()),
        BranchView::BoundOverSourcePath { .. } | BranchView::Interposed(_) => {
            refuse_copy(view.visible_path())
        }
    }
}

/// Refuse a launch that works in one of `working_dirs`, or is given one of
/// `granted`, when that path is or lies in a credential folder, by its name or
/// through a link.
///
/// # Errors
///
/// When the launch is refused, naming the path and the folder.
pub(crate) fn refuse_credential_folders(working_dirs: &[&Path], granted: &[PathBuf]) -> Result<()> {
    let homes = credential_homes()?;
    for path in working_dirs.iter().copied().chain(granted.iter().map(PathBuf::as_path)) {
        let name = std::path::absolute(path)?;
        // One that cannot be resolved cannot be entered or mounted either:
        // its name decides here, and the sandbox deals with the rest.
        let resolved = resolve_named_path(&name).ok();
        let spellings: Vec<PathBuf> = std::iter::once(name.clone()).chain(resolved).collect();
        if let Some(folder) = credential_folder_around(&spellings, &homes) {
            anyhow::bail!(
                "the sandbox is not started: {} is or lies in {}, a credential folder that every \
                 sandbox hides. Use another folder",
                name.display(),
                folder.display()
            );
        }
    }
    Ok(())
}

/// Refuse a launch before a provider copies `source` for it, when the copy
/// would show a place that sandboxes hide: `source` is or lies in a folder of
/// logins, or it holds a home folder, such a folder or a state folder of Agent
/// Harbor.
///
/// # Errors
///
/// When the launch is refused, naming the folder, or when a place cannot be
/// resolved, so that the comparison is not possible.
pub(crate) fn refuse_copy(source: &Path) -> Result<()> {
    match copy_refusal(source)? {
        Some(refusal) => Err(refusal),
        None => Ok(()),
    }
}

/// Why a copy of `source` is refused ([`refuse_copy`]), or `None`.
///
/// # Errors
///
/// When a place cannot be resolved, so that the comparison is not possible:
/// such a launch is refused whatever the provider.
fn copy_refusal(source: &Path) -> Result<Option<anyhow::Error>> {
    if let Err(refusal) = refuse_credential_folders(&[source], &[]) {
        return Ok(Some(refusal));
    }
    let source = resolve_named_path(&std::path::absolute(source)?).with_context(|| {
        format!(
            "the sandbox is not started: the workspace {} cannot be resolved",
            source.display()
        )
    })?;
    let hiding = SandboxHiding::of_this_host()?;
    let logins: Vec<PathBuf> = hiding.homes.into_iter().chain(hiding.logins).collect();
    if let Some(place) = logins.iter().find(|place| source.starts_with(place)) {
        return Ok(Some(anyhow::anyhow!(
            "the sandbox is not started: the workspace {} is or lies in {}, which holds logins, \
             and would be copied out of it. Use another folder",
            source.display(),
            place.display()
        )));
    }
    let homes = credential_homes()?;
    let lookup = |key: &str| std::env::var_os(key);
    let daemon_dir = daemon_database_dir(StatePlatform::Linux, &lookup, None);
    let state = linux_state_roots_to_hide(&lookup, daemon_dir.as_deref());
    let places = homes
        .iter()
        .cloned()
        .chain(credential_folders(&homes))
        .chain(logins)
        .chain(state);
    for place in places {
        // A missing place, or a link to one, is in no copy.
        if matches!(place.try_exists(), Ok(false)) {
            continue;
        }
        // Resolved: a link in the workspace is copied as a link, and what it
        // leads to is covered where it lies.
        let Some(resolved) = resolve_own_place(&place)? else {
            continue;
        };
        if resolved.starts_with(&source) {
            return Ok(Some(anyhow::anyhow!(
                "the sandbox is not started: the workspace {} holds {}, which a sandbox hides, \
                 and a copy of the workspace would show it. Start in a folder that does not hold \
                 it, or without a copy: `ah sandbox --fs-snapshots disable`, `ah agent start \
                 --working-copy in-place`",
                source.display(),
                place.display()
            )));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A workspace that cannot be resolved (a link to nothing) is an error,
    /// not a refusal that a provider could lift.
    #[test]
    fn a_workspace_that_cannot_be_resolved_is_an_error_and_not_a_refusal() {
        let temp = tempfile::tempdir().unwrap();
        let link = temp.path().join("workspace");
        std::os::unix::fs::symlink(temp.path().join("missing"), &link).unwrap();
        let error = copy_refusal(&link).expect_err("an unresolvable workspace is an error");
        assert!(
            format!("{error:#}").contains("cannot be resolved"),
            "{error:#}"
        );
    }

    /// Only a ZFS clone, whose folder every sandbox covers, is out of sight.
    #[test]
    fn a_copy_is_hidden_only_in_the_covered_folder_of_zfs_clones() {
        assert!(
            hides_its_copy(&SnapshotProviderKind::Zfs),
            "the sandbox covers a ZFS clone"
        );
        for kind in [
            SnapshotProviderKind::Git,
            SnapshotProviderKind::Btrfs,
            SnapshotProviderKind::AgentHarborFs,
        ] {
            assert!(!hides_its_copy(&kind), "a copy of {kind:?} stays visible");
        }
    }
}
