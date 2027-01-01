// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The places a sandboxed launch names, checked before it copies its workspace
//! or starts its command (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.2).
//!
//! A sandbox covers what it hides at the path where it lies. Four kinds of
//! launch do not fit that, and all are refused here:
//!
//! - one that works in `/`, or is given it, by its name or through a link: the
//!   second view of the whole tree would have no covers;
//! - one that works in a credential folder, or is given one: its command would
//!   find the empty folder that covers it;
//! - one that is given a folder which its user or configuration also hides;
//! - one whose workspace holds hidden places while a snapshot provider makes a
//!   copy of the workspace that the sandbox also shows at the copy's own path,
//!   where nothing covers them.
//!
//! The launcher itself refuses the first two kinds again
//! (`sandbox_core::process::{whole_tree, credential_folders}`), for every
//! caller.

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
use crate::agent::data_source_grant::directory_exposure;
use crate::branch_context::{BranchView, inherited_branch_view};
use crate::data_access_cmd::configured_data_access_policy;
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
    refuse_whole_tree(working_dir, &granted)?;
    refuse_credential_folders(&[working_dir], &granted)?;
    refuse_grants_that_the_command_hides(working_dir, source, config, &granted)?;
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

/// [`refuse_hidden_grants`] for an `ah sandbox` launch with `config` that works
/// in `working_dir`, in the workspace `source`.
///
/// `granted` are the names it was given. [`check_command`] asks for the paths in
/// `config`, whose links are resolved by then; the command asks for the names of
/// those links, since a name in a hidden folder counts by where it lies.
///
/// # Errors
///
/// Those of [`refuse_hidden_grants`].
pub(crate) fn refuse_grants_that_the_command_hides(
    working_dir: &Path,
    source: &Path,
    config: &SandboxConfig,
    granted: &[PathBuf],
) -> Result<()> {
    let sources = directory_exposure(&configured_data_access_policy(), &[], &[])?.hidden;
    let blacklist: Vec<PathBuf> = config.blacklist_paths.iter().map(PathBuf::from).collect();
    let hidden = hidden_by_the_person(&blacklist, &sources, "`ah agent start --data-source`");
    refuse_hidden_grants(granted, &hidden, &[working_dir, source])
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

/// Refuse a launch that works in `working_dir`, or is given one of `granted`,
/// when that path is `/` or a link leads there: a second view of the whole
/// tree would show what the sandbox covers in the first.
///
/// # Errors
///
/// When the launch is refused, naming the path.
pub(crate) fn refuse_whole_tree(working_dir: &Path, granted: &[PathBuf]) -> Result<()> {
    use sandbox_core::process::whole_tree::{is_whole_tree, refusal};

    let mut places = std::iter::once(working_dir).chain(granted.iter().map(PathBuf::as_path));
    if let Some(place) = places.find(|place| is_whole_tree(place)) {
        anyhow::bail!("the sandbox is not started: {}", refusal(place));
    }
    Ok(())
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

/// What the user or the configuration hides from a launch, each path with why
/// it is hidden and the way out: `blacklist`, and `sources`, the paths of the
/// data sources it is not granted, which `grant` would grant.
pub(crate) fn hidden_by_the_person(
    blacklist: &[PathBuf],
    sources: &[PathBuf],
    grant: &str,
) -> Vec<(PathBuf, String)> {
    let listed = "`--blacklist` or `blacklist-paths` hides it. Take it off that list, or give the \
                  launch a folder below it";
    let policy = configured_data_access_policy();
    let why = |path: &PathBuf| {
        let source = policy.directories().find(|source| source.path == *path);
        source.map_or_else(
            || "it belongs to a data source of the configuration".to_string(),
            |source| {
                let name = &source.source;
                format!("it is the data source {name}, which {grant} {name} grants")
            },
        )
    };
    let listed = blacklist.iter().map(|path| (path.clone(), listed.to_string()));
    listed.chain(sources.iter().map(|path| (path.clone(), why(path)))).collect()
}

/// Refuse a launch whose user or configuration names in `granted` a folder that
/// they also hide, in `hidden` ([`hidden_by_the_person`]): by its name, through a link, or by a name in the
/// hidden folder that leads to a folder around it. A sandbox shows what it is
/// given, so the hidden folder would be there after all.
///
/// A folder around a hidden one, named from outside it, is an ordinary grant:
/// the hidden folder is covered in it. So is a folder below. `own` is what the
/// launch shows whoever names it: its workspace, a data source it is granted.
///
/// # Errors
///
/// When the launch is refused, naming both paths.
pub(crate) fn refuse_hidden_grants(
    granted: &[PathBuf],
    hidden: &[(PathBuf, String)],
    own: &[&Path],
) -> Result<()> {
    // A path that cannot be resolved counts by its name.
    let place = |name: &Path| resolve_named_path(name).unwrap_or_else(|_| name.to_path_buf());
    let own: Vec<PathBuf> = own
        .iter()
        .map(|path| std::path::absolute(path).map(|name| place(&name)))
        .collect::<std::io::Result<_>>()?;
    for path in granted {
        let name = std::path::absolute(path)?;
        let leads_to = place(&name);
        if own.contains(&leads_to) {
            continue;
        }
        let lies_in = name.parent().map(place);
        for (hidden, why) in hidden {
            let hidden_place = place(hidden);
            let inside = name.starts_with(hidden)
                || lies_in.as_ref().is_some_and(|folder| folder.starts_with(&hidden_place));
            anyhow::ensure!(
                leads_to != hidden_place && !(inside && hidden_place.starts_with(&leads_to)),
                "the sandbox is not started: it is given {}, which is or leads to {} or a folder \
                 around it, and that is hidden from it: {why}",
                name.display(),
                hidden.display()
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

    /// `ah sandbox` refuses a link to `/`, writable or as an overlay, before
    /// anything else is looked at. (`ah agent start` asks the same function;
    /// `tests/sandbox_hidden_logins_linux.rs` starts it.)
    #[test]
    fn a_sandbox_command_given_a_link_to_the_whole_tree_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let link = temp.path().join("link");
        std::os::unix::fs::symlink("/", &link).unwrap();
        let paths = vec![link.to_string_lossy().to_string()];
        let writable = SandboxConfig {
            rw_paths: paths.clone(),
            ..SandboxConfig::default()
        };
        let overlay = SandboxConfig {
            overlay_paths: paths,
            ..SandboxConfig::default()
        };
        for (way, config) in [("writable", writable), ("overlay", overlay)] {
            let said = check_command(
                temp.path(),
                temp.path(),
                &config,
                &[],
                FsSnapshotsType::Disable,
            )
            .err()
            .map(|error| format!("{error:#}"))
            .unwrap_or_default();
            assert!(
                said.contains("it leads to /, all files of this computer"),
                "{way}: a link to the whole tree must be refused, got {said:?}"
            );
        }
    }

    /// A grant is refused when its place is a hidden folder, whatever name
    /// leads there, and when a name in the hidden folder leads around it. The
    /// controls go on: a folder around a hidden one, a folder below it, what
    /// the launch shows anyway, and everything when nothing is hidden.
    #[test]
    fn a_grant_of_a_hidden_folder_is_refused_and_one_around_or_below_is_not() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let (srv, hidden) = (base.join("srv"), base.join("srv/finance"));
        std::fs::create_dir_all(hidden.join("open")).unwrap();
        let link = |at: PathBuf, target: &Path| {
            std::os::unix::fs::symlink(target, &at).unwrap();
            at
        };
        let to_hidden = link(base.join("to-hidden"), &hidden);
        let to_srv = link(base.join("to-srv"), &srv);
        let back = link(hidden.join("back"), &hidden);
        let up = link(hidden.join("up"), &srv);
        let to_open = link(base.join("to-open"), &hidden.join("open"));
        let refused = |grant: &Path, hidden: &[PathBuf], own: &[&Path]| {
            let hidden: Vec<(PathBuf, String)> =
                hidden.iter().map(|path| (path.clone(), "why".to_string())).collect();
            refuse_hidden_grants(&[grant.to_path_buf()], &hidden, own)
                .err()
                .map(|error| format!("{error:#}"))
        };
        for listed in [&hidden, &to_hidden] {
            let list = std::slice::from_ref(listed);
            for grant in [&hidden, &to_hidden, &back, &up, &to_hidden.join("up")] {
                let said = refused(grant, list, &[]).unwrap_or_default();
                let named = [grant, listed].map(|path| path.display().to_string());
                assert!(
                    named.iter().all(|path| said.contains(path)),
                    "{grant:?} must be refused beside the hidden {listed:?}, got {said:?}"
                );
                assert_eq!(refused(grant, &[], &[]), None, "{grant:?}, nothing hidden");
            }
            for grant in [&srv, &to_srv, &hidden.join("open"), &to_open] {
                assert_eq!(
                    refused(grant, list, &[]),
                    None,
                    "{grant:?}, hidden {listed:?}"
                );
            }
            assert_eq!(refused(&to_hidden, list, &[&hidden]), None, "the workspace");
        }
        // The inner one of two hidden folders.
        let both = [hidden.clone(), hidden.join("open")];
        let said = refused(&to_open, &both, &[]).unwrap_or_default();
        assert!(
            said.contains("srv/finance/open"),
            "the inner one, got {said:?}"
        );
    }

    /// A link in a hidden folder that leads around it is refused by its name.
    /// The place it leads to, which is all the sandbox is given, is an ordinary
    /// folder, so asking for that alone would let the launch start.
    #[test]
    fn a_link_in_a_hidden_folder_that_leads_around_it_is_refused_by_its_name() {
        let temp = tempfile::tempdir().unwrap();
        let around = temp.path().canonicalize().unwrap().join("srv");
        let hidden = around.join("finance");
        std::fs::create_dir_all(&hidden).unwrap();
        let up = hidden.join("up");
        std::os::unix::fs::symlink(&around, &up).unwrap();
        let config = SandboxConfig {
            blacklist_paths: vec![hidden.to_string_lossy().to_string()],
            ..SandboxConfig::default()
        };
        let refused = |granted: &Path| {
            let granted = [granted.to_path_buf()];
            refuse_grants_that_the_command_hides(temp.path(), temp.path(), &config, &granted)
                .err()
                .map(|error| format!("{error:#}"))
        };
        assert_eq!(refused(&around), None, "the place alone");
        let said = refused(&up).unwrap_or_default();
        assert!(said.contains(&up.display().to_string()), "got {said:?}");
    }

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
