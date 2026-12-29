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
    let tmpfs_size = config.tmpfs_size.as_deref();
    match provider {
        FsSnapshotsType::Disable => Ok(()),
        FsSnapshotsType::Zfs if hides_its_copy(&SnapshotProviderKind::Zfs, tmpfs_size) => Ok(()),
        FsSnapshotsType::Auto => {
            let Err(refusal) = refuse_copy(source) else {
                return Ok(());
            };
            // Few workspaces come this far, so the probe, which can be slow,
            // is made a second time only for them.
            let probed = ah_fs_snapshots::probe_all_providers(source)?;
            match ah_fs_snapshots::select_best_provider_index(&probed) {
                Some(best) if !hides_its_copy(&probed[best].kind, tmpfs_size) => Err(refusal),
                _ => Ok(()),
            }
        }
        _ => refuse_copy(source),
    }
}

/// Whether `ah sandbox` shows the copy that a provider of `kind` makes at the
/// workspace's own path alone, where the covers lie. A ZFS clone is mounted
/// below `/tmp`, which the sandbox replaces with a private one unless
/// `tmpfs_size` turns that off. The copies of the other providers lie at
/// places that stay visible.
fn hides_its_copy(kind: &SnapshotProviderKind, tmpfs_size: Option<&str>) -> bool {
    matches!(kind, SnapshotProviderKind::Zfs) && !matches!(tmpfs_size, Some("" | "0"))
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
    let homes = credential_homes();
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
    refuse_credential_folders(&[source], &[])?;
    let source = resolve_named_path(&std::path::absolute(source)?).with_context(|| {
        format!(
            "the sandbox is not started: the workspace {} cannot be resolved",
            source.display()
        )
    })?;
    let hiding = SandboxHiding::of_this_host()?;
    let logins: Vec<PathBuf> = hiding.homes.into_iter().chain(hiding.logins).collect();
    if let Some(place) = logins.iter().find(|place| source.starts_with(place)) {
        anyhow::bail!(
            "the sandbox is not started: the workspace {} is or lies in {}, which holds logins, \
             and would be copied out of it. Use another folder",
            source.display(),
            place.display()
        );
    }
    let homes = credential_homes();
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
            anyhow::bail!(
                "the sandbox is not started: the workspace {} holds {}, which a sandbox hides, \
                 and a copy of the workspace would show it. Start in a folder that does not hold \
                 it, or without a copy: `ah sandbox --fs-snapshots disable`, `ah agent start \
                 --working-copy in-place`",
                source.display(),
                place.display()
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only a ZFS clone below a private `/tmp` is out of sight.
    #[test]
    fn a_copy_is_hidden_only_below_a_private_tmp() {
        let zfs = SnapshotProviderKind::Zfs;
        assert!(
            hides_its_copy(&zfs, None) && hides_its_copy(&zfs, Some("256m")),
            "a private /tmp hides a ZFS clone"
        );
        assert!(
            !hides_its_copy(&zfs, Some("0")),
            "the host's /tmp shows a ZFS clone"
        );
        for kind in [
            SnapshotProviderKind::Git,
            SnapshotProviderKind::Btrfs,
            SnapshotProviderKind::AgentHarborFs,
        ] {
            assert!(
                !hides_its_copy(&kind, Some("256m")),
                "a copy of {kind:?} stays visible"
            );
        }
    }
}
