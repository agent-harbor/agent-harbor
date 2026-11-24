// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A real filesystem round trip through a snapshot provider: mount a
//! workspace, write, snapshot, branch, read the snapshot's content back in
//! the branch, then clean everything up.
//!
//! The check runs it with the AgentHarborFS provider in FSKit mode under the
//! user's home, which proves what an enabled extension alone does not: that
//! the installed extension mounts, serves writes and keeps snapshots and
//! branches apart (BPP-M4 (c), agreed with agent-upgrades for zah/dotfiles#8).
//! It is written over [`FsSnapshotProvider`], so its sequence and its error
//! reporting are tested on any platform.

use ah_fs_snapshots_traits::{FsSnapshotProvider, PreparedWorkspace, WorkingCopyMode};
use std::fs;
use std::path::Path;

/// The file the round trip writes in the workspace.
pub const MARKER_FILE: &str = "ah-install-check.txt";

/// Run the round trip in `base`, which must not exist yet; it is created
/// with one seed file and removed afterwards. Returns a one-line summary, or
/// an error that names the step that failed (and any cleanup that failed
/// after it).
pub fn fs_roundtrip(
    provider: &dyn FsSnapshotProvider,
    base: &Path,
    nonce: &str,
) -> Result<String, String> {
    if base.symlink_metadata().is_ok() {
        return Err(format!("prepare: {} already exists", base.display()));
    }
    fs::create_dir_all(base).map_err(|e| format!("prepare: create {}: {e}", base.display()))?;
    let mut opened: Vec<PreparedWorkspace> = Vec::new();
    let result = steps(provider, base, nonce, &mut opened);

    // Clean up in reverse order (the branch before the workspace it came
    // from), whatever happened above.
    let mut cleanup_errors = Vec::new();
    for ws in opened.iter().rev() {
        if let Err(e) = provider.cleanup(&ws.cleanup_token) {
            cleanup_errors.push(format!("cleanup of {}: {e}", ws.exec_path.display()));
        }
    }
    if let Err(e) = fs::remove_dir_all(base) {
        cleanup_errors.push(format!("remove {}: {e}", base.display()));
    }

    match (result, cleanup_errors.is_empty()) {
        (Ok(summary), true) => Ok(summary),
        (Ok(_), false) => Err(cleanup_errors.join("; ")),
        (Err(e), true) => Err(e),
        (Err(e), false) => Err(format!("{e}; then {}", cleanup_errors.join("; "))),
    }
}

fn steps(
    provider: &dyn FsSnapshotProvider,
    base: &Path,
    nonce: &str,
    opened: &mut Vec<PreparedWorkspace>,
) -> Result<String, String> {
    fs::write(base.join("README.md"), "Agent Harbor install check\n")
        .map_err(|e| format!("prepare: seed {}: {e}", base.display()))?;

    let ws = provider
        .prepare_writable_workspace(base, WorkingCopyMode::CowOverlay)
        .map_err(|e| format!("mount: {e}"))?;
    opened.push(ws.clone());
    if ws.exec_path == base {
        return Err(format!(
            "mount: the provider served {} in place instead of mounting it",
            base.display()
        ));
    }

    let marker = ws.exec_path.join(MARKER_FILE);
    fs::write(&marker, nonce).map_err(|e| format!("write {}: {e}", marker.display()))?;
    let read =
        fs::read_to_string(&marker).map_err(|e| format!("read back {}: {e}", marker.display()))?;
    if read != nonce {
        return Err(format!(
            "read back {}: wrote {nonce:?}, read {read:?}",
            marker.display()
        ));
    }
    let seed = ws.exec_path.join("README.md");
    if !seed.is_file() {
        return Err(format!(
            "mount: the workspace does not show {}",
            seed.display()
        ));
    }

    let snap = provider
        .snapshot_now(&ws, Some("check-macos-install"))
        .map_err(|e| format!("snapshot: {e}"))?;

    // Changed after the snapshot: the branch must not see this.
    fs::write(&marker, "changed after the snapshot")
        .map_err(|e| format!("write after the snapshot {}: {e}", marker.display()))?;

    let branch = provider
        .branch_from_snapshot(&snap, WorkingCopyMode::CowOverlay)
        .map_err(|e| format!("branch: {e}"))?;
    opened.push(branch.clone());
    let branch_marker = branch.exec_path.join(MARKER_FILE);
    let in_branch = fs::read_to_string(&branch_marker)
        .map_err(|e| format!("branch: read {}: {e}", branch_marker.display()))?;
    if in_branch != nonce {
        return Err(format!(
            "branch: {} holds {in_branch:?}, not the snapshot's {nonce:?}",
            branch_marker.display()
        ));
    }
    let branch_only = branch.exec_path.join("branch-only.txt");
    fs::write(&branch_only, "branch")
        .map_err(|e| format!("branch: write {}: {e}", branch_only.display()))?;
    if ws.exec_path.join("branch-only.txt").exists() {
        return Err("branch: a file written in the branch appears in the workspace".to_string());
    }

    Ok(format!(
        "mounted {}, wrote, snapshot {}, branch at {} reads the snapshot's content; cleaned up",
        ws.exec_path.display(),
        snap.id,
        branch.exec_path.display()
    ))
}
