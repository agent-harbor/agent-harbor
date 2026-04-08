// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared helpers for AgentFS mount point resolution and control path validation.
//!
//! These functions are used by both the low-level `ah agent fs` plumbing commands
//! and the user-facing `ah agent branch` porcelain commands.

use anyhow::Result;
use std::path::{Path, PathBuf};

/// Get the default AgentFS mount point.
///
/// Uses `$XDG_RUNTIME_DIR/agentfs` if available (typically `/run/user/<uid>/agentfs`),
/// otherwise falls back to `/tmp/agentfs`.
///
/// We prefer XDG_RUNTIME_DIR because:
/// 1. It's the XDG standard for runtime files
/// 2. It's per-user and secure (mode 0700)
/// 3. It's outside `/tmp`, so sandbox `/tmp` isolation won't hide the FUSE mount
pub fn default_mount_point() -> PathBuf {
    if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") {
        PathBuf::from(runtime_dir).join("agentfs")
    } else {
        // Fallback for systems without XDG_RUNTIME_DIR
        PathBuf::from("/tmp/agentfs")
    }
}

/// Get the mount point from an optional override or use the default.
pub fn get_mount_point(mount: Option<PathBuf>) -> PathBuf {
    mount.unwrap_or_else(default_mount_point)
}

/// Validate that the AgentFS control file exists at the given mount point.
///
/// Returns the control file path on success, or an error if the control file
/// is not found (typically means the AgentFS daemon is not running).
pub fn ensure_control_path(mount_point: &Path) -> Result<PathBuf> {
    let control_path = mount_point.join(".agentfs").join("control");
    if !control_path.exists() {
        return Err(anyhow::anyhow!(
            "AgentFS control file not found at {:?}. Is the filesystem mounted?",
            control_path
        ));
    }
    Ok(control_path)
}

/// Branch info returned from the control protocol.
#[derive(Clone, Debug)]
pub struct BranchInfo {
    pub id: String,
    pub name: Option<String>,
}

/// Fetch the list of branches from the AgentFS daemon.
#[cfg(feature = "agentfs")]
pub async fn fetch_branch_list(mount: Option<PathBuf>) -> Result<Vec<BranchInfo>> {
    use crate::transport::{ControlTransport, build_branch_list_request, send_control_request};

    let mount_point = get_mount_point(mount);
    ensure_control_path(&mount_point)?;

    let transport = ControlTransport::new(mount_point)?;
    let request = build_branch_list_request();

    match send_control_request(transport, request).await {
        Ok(agentfs_proto::Response::BranchList(list)) => {
            let branches = list
                .branches
                .into_iter()
                .map(|b| BranchInfo {
                    id: String::from_utf8_lossy(&b.id).into_owned(),
                    name: b.name.map(|n| String::from_utf8_lossy(&n).into_owned()),
                })
                .collect();
            Ok(branches)
        }
        Ok(agentfs_proto::Response::Error(err)) => Err(anyhow::anyhow!(
            "branch_list failed: {} (errno={})",
            String::from_utf8_lossy(&err.error),
            err.code.unwrap_or_default()
        )),
        Ok(other) => Err(anyhow::anyhow!("unexpected response: {:?}", other)),
        Err(e) => Err(anyhow::anyhow!("control request failed: {}", e)),
    }
}

#[cfg(not(feature = "agentfs"))]
pub async fn fetch_branch_list(_mount: Option<PathBuf>) -> Result<Vec<BranchInfo>> {
    Err(anyhow::anyhow!(
        "AgentFS support not compiled in; enable the 'agentfs' feature"
    ))
}

/// Resolve the branch directory path within the AgentFS mount.
pub fn resolve_branch_path(mount_point: &Path, branch_id: &str) -> Result<PathBuf> {
    let branch_path = mount_point.join("branches").join(branch_id);
    if !branch_path.exists() {
        return Err(anyhow::anyhow!(
            "Branch directory not found at {:?}. Does branch '{}' exist?",
            branch_path,
            branch_id
        ));
    }
    Ok(branch_path)
}
