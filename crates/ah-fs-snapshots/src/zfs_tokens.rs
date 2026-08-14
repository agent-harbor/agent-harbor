// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Pure parsing/derivation of ZFS ephemeral-workspace cleanup tokens.
//!
//! These two functions carry no substrate dependency: they translate between a
//! durable [`ResourceIntent`] and the transport token that names the exact
//! child-before-parent closure a cleanup is authorized to destroy. `ah-cli`
//! needs them on EVERY platform (branch bookkeeping and the `zfs:` cleanup
//! dispatch are not cfg-gated), whereas the provider that acts on the result is
//! POSIX-only because the privileged snapshot daemon is. Keeping them out of
//! the unix-gated [`crate::zfs`] module is what lets both hold at once.

use ah_fs_snapshots_traits::Result;
use ah_local_db::ResourceIntent;

/// Reconstruct the exact ephemeral workspace closure authorized by a durable
/// resource intent. The transport token is derived from the immutable R1 plan,
/// so a truncated or substituted cleanup token cannot omit an origin snapshot.
pub fn zfs_workspace_cleanup_token_from_intent(intent: &ResourceIntent) -> anyhow::Result<String> {
    if intent.resource_kind.ends_with("workspace-clone") || intent.resource_kind == "clone" {
        return Ok(format!("zfs:branch:{}", intent.planned_name));
    }
    if intent.resource_kind.ends_with("workspace-closure") || intent.resource_kind == "closure" {
        let suffix = format!(
            "{}{}",
            crate::resource_provider::zfs_identity::ZFS_BRANCH_MARKER,
            intent.branch_id
        );
        let dataset = intent.planned_name.strip_suffix(&suffix).ok_or_else(|| {
            anyhow::anyhow!(
                "ZFS closure intent {} has a planned clone outside its durable branch identity",
                intent.id
            )
        })?;
        let snapshot =
            crate::resource_provider::zfs_identity::plan_snapshot_name(dataset, &intent.branch_id);
        return Ok(format!(
            "zfs:cow-v2:{}:{snapshot}{}",
            snapshot.len(),
            intent.planned_name
        ));
    }
    anyhow::bail!(
        "ZFS intent {} has unsupported resource kind {:?}",
        intent.id,
        intent.resource_kind
    )
}

/// Parse an ephemeral cleanup token into exact child-before-parent targets.
pub fn zfs_cleanup_targets(token: &str) -> Result<Vec<String>> {
    if let Some(rest) = token.strip_prefix("zfs:cow-v2:") {
        let (snapshot_len, targets) = rest.split_once(':').ok_or_else(|| {
            ah_fs_snapshots_traits::Error::provider("invalid ZFS CoW v2 cleanup token")
        })?;
        let snapshot_len = snapshot_len.parse::<usize>().map_err(|_| {
            ah_fs_snapshots_traits::Error::provider("invalid ZFS CoW v2 snapshot length")
        })?;
        let snapshot = targets.get(..snapshot_len).ok_or_else(|| {
            ah_fs_snapshots_traits::Error::provider("invalid ZFS CoW v2 snapshot boundary")
        })?;
        let clone = targets.get(snapshot_len..).ok_or_else(|| {
            ah_fs_snapshots_traits::Error::provider("invalid ZFS CoW v2 clone boundary")
        })?;
        if snapshot.is_empty() || clone.is_empty() {
            return Err(ah_fs_snapshots_traits::Error::provider(
                "invalid empty ZFS CoW v2 cleanup target",
            ));
        }
        Ok(vec![clone.to_string(), snapshot.to_string()])
    } else if let Some(rest) = token.strip_prefix("zfs:cow:") {
        let (snapshot, clone) = rest.split_once(':').ok_or_else(|| {
            ah_fs_snapshots_traits::Error::provider("invalid ZFS CoW cleanup token")
        })?;
        if snapshot.is_empty() || clone.is_empty() {
            return Err(ah_fs_snapshots_traits::Error::provider(
                "invalid empty ZFS CoW cleanup target",
            ));
        }
        Ok(vec![clone.to_string(), snapshot.to_string()])
    } else if let Some(clone) = token.strip_prefix("zfs:branch:") {
        if clone.is_empty() {
            return Err(ah_fs_snapshots_traits::Error::provider(
                "invalid empty ZFS branch cleanup target",
            ));
        }
        Ok(vec![clone.to_string()])
    } else {
        Err(ah_fs_snapshots_traits::Error::provider(
            "cleanup token does not identify an ephemeral ZFS workspace",
        ))
    }
}
