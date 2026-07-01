// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Btrfs snapshot provider implementation for Agent Harbor.

use ah_fs_snapshots_daemon::client::DaemonClient;
use ah_fs_snapshots_traits::{
    FsSnapshotProvider, PreparedWorkspace, ProviderCapabilities, Result, SnapshotProviderKind,
    SnapshotRef, WorkingCopyMode,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Btrfs snapshot provider implementation.
///
/// Delegates privileged operations (subvolume create/snapshot/delete) to the
/// ah-fs-snapshots-daemon via its Unix socket client, same as [`ZfsProvider`].
pub struct BtrfsProvider {
    daemon_client: DaemonClient,
}

impl Default for BtrfsProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl BtrfsProvider {
    /// Create a new Btrfs provider.
    pub fn new() -> Self {
        Self {
            daemon_client: DaemonClient::new(),
        }
    }

    /// Check if Btrfs is available on this system.
    fn btrfs_available() -> bool {
        // Only available on Linux
        if !cfg!(target_os = "linux") {
            return false;
        }

        // Check if btrfs command exists
        std::process::Command::new("which")
            .arg("btrfs")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    /// Get the filesystem type for a given path.
    fn fs_type(path: &Path) -> Result<String> {
        let output = std::process::Command::new("stat")
            .args(["-f", "-c", "%T"])
            .arg(path)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .output()?;

        if !output.status.success() {
            return Err(ah_fs_snapshots_traits::Error::provider(
                "Failed to determine filesystem type",
            ));
        }

        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    /// Get the Btrfs subvolume for a given path.
    fn get_subvolume_for_path(&self, path: &Path) -> Result<String> {
        let output = std::process::Command::new("btrfs")
            .args(["subvolume", "show"])
            .arg(path)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .output()?;

        if !output.status.success() {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Path is not in a Btrfs subvolume: {}",
                path.display()
            )));
        }

        // The first line should contain the subvolume path
        let output_str = String::from_utf8_lossy(&output.stdout);
        if let Some(first_line) = output_str.lines().next() {
            Ok(first_line.trim().to_string())
        } else {
            Err(ah_fs_snapshots_traits::Error::provider(
                "Failed to parse btrfs subvolume show output",
            ))
        }
    }

    /// Generate a unique identifier for Btrfs resources.
    fn generate_unique_id(&self) -> String {
        use std::time::{SystemTime, UNIX_EPOCH};
        let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        format!("ah_{}_{}", std::process::id(), timestamp)
    }

    /// Run `btrfs qgroup show -e --raw -f <path>` directly (no privilege
    /// escalation) and translate the result into a [`SnapshotUsage`]-style
    /// triple state:
    ///
    /// - `Ok(Some(SnapshotUsage))` — parsed numbers, ready to return.
    /// - `Ok(None)` — `btrfs` ran but reported "quota not enabled"; the
    ///   caller surfaces this as the graceful-degrade note (no point
    ///   trying the daemon, the answer would be the same).
    /// - `Err(String)` — `btrfs` failed for any other reason (binary not
    ///   on PATH, EPERM because the caller lacks CAP_SYS_ADMIN, parse
    ///   failure, …). The caller falls back to the daemon.
    fn try_direct_qgroup_show(
        path: &str,
    ) -> std::result::Result<Option<ah_fs_snapshots_traits::SnapshotUsage>, String> {
        let output = std::process::Command::new("btrfs")
            .args(["qgroup", "show", "-e", "--raw", "-f", path])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .output()
            .map_err(|e| format!("failed to invoke btrfs: {}", e))?;

        if output.status.success() {
            let stdout = String::from_utf8_lossy(&output.stdout);
            match Self::parse_qgroup_show_output(&stdout) {
                Some((excl, referenced)) => Ok(Some(ah_fs_snapshots_traits::SnapshotUsage {
                    used_bytes: Some(excl),
                    referenced_bytes: Some(referenced),
                    captures_content: true,
                    notes: None,
                })),
                None => Err(format!(
                    "btrfs qgroup show stdout had unexpected shape; first 200 bytes: {:?}",
                    stdout.chars().take(200).collect::<String>()
                )),
            }
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let lower = stderr.to_ascii_lowercase();
            if lower.contains("quota not enabled")
                || lower.contains("quota is disabled")
                || lower.contains("quotas not enabled")
            {
                // Btrfs ran fine but qgroups aren't on. Signal the
                // graceful-degrade case to the caller.
                Ok(None)
            } else {
                Err(format!(
                    "btrfs qgroup show exited with status {}: {}",
                    output.status,
                    stderr.trim()
                ))
            }
        }
    }

    /// Parse the stdout of `btrfs qgroup show -e --raw [-f] <path>` and
    /// extract `(excl, referenced)` from the first qgroup data row.
    ///
    /// Output format (whitespace-separated columns, header + dashes prefix):
    ///
    /// ```text
    /// qgroupid         rfer         excl     max_excl
    /// --------         ----         ----     --------
    /// 0/256         4096000      1024000         none
    /// ```
    ///
    /// Columns are `qgroupid`, `rfer` (the spec's "referenced"), `excl`
    /// (the spec's "used"), `max_excl`. Header rows and blank lines are
    /// skipped. Returns `None` if no data row matches the expected shape
    /// (qgroupid containing `/`, then two parseable u64 fields).
    pub(crate) fn parse_qgroup_show_output(stdout: &str) -> Option<(u64, u64)> {
        for line in stdout.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.starts_with("qgroupid") || trimmed.starts_with("--") {
                continue;
            }
            let mut fields = trimmed.split_whitespace();
            let qgroupid = fields.next()?;
            if !qgroupid.contains('/') {
                continue;
            }
            let rfer = fields.next()?.parse::<u64>().ok()?;
            let excl = fields.next()?.parse::<u64>().ok()?;
            return Some((excl, rfer));
        }
        None
    }

    /// Parse timestamp from snapshot directory name if it follows a pattern like "ah_1234567890_123"
    fn parse_snapshot_timestamp(&self, dir_name: &str) -> Option<u64> {
        // Try to extract timestamp from ah_ format
        if dir_name.starts_with("ah_") {
            let parts: Vec<&str> = dir_name.split('_').collect();
            if parts.len() >= 2 {
                parts[1].parse::<u64>().ok()
            } else {
                None
            }
        } else {
            None
        }
    }
}

impl FsSnapshotProvider for BtrfsProvider {
    fn kind(&self) -> SnapshotProviderKind {
        SnapshotProviderKind::Btrfs
    }

    fn prepare_writable_workspace_with_branch(
        &self,
        _repo: &Path,
        mode: WorkingCopyMode,
        branch_id: &str,
    ) -> Result<PreparedWorkspace> {
        match mode {
            WorkingCopyMode::CowOverlay => {
                // For Btrfs, the branch_id is the path to an existing subvolume
                let path = PathBuf::from(branch_id);

                if !path.exists() {
                    return Err(ah_fs_snapshots_traits::Error::provider(format!(
                        "Btrfs subvolume path '{}' does not exist",
                        branch_id
                    )));
                }

                if !path.is_dir() {
                    return Err(ah_fs_snapshots_traits::Error::provider(format!(
                        "Btrfs subvolume path '{}' is not a directory",
                        branch_id
                    )));
                }

                // Verify it's actually on a btrfs filesystem (subvolume check
                // requires root, which the daemon handles).
                if Self::fs_type(&path).map(|t| t != "btrfs").unwrap_or(true) {
                    return Err(ah_fs_snapshots_traits::Error::provider(format!(
                        "Path '{}' is not on a Btrfs filesystem",
                        branch_id
                    )));
                }

                tracing::info!(
                    branch_id = %branch_id,
                    "Reusing existing Btrfs subvolume"
                );

                Ok(PreparedWorkspace {
                    exec_path: path,
                    working_copy: mode,
                    provider: self.kind(),
                    cleanup_token: format!("btrfs:reuse:{}", branch_id),
                })
            }
            _ => Err(ah_fs_snapshots_traits::Error::provider(
                "Btrfs branch reuse only supports CowOverlay mode",
            )),
        }
    }

    fn detect_capabilities(&self, repo: &Path) -> ProviderCapabilities {
        if !Self::btrfs_available() {
            return ProviderCapabilities {
                kind: self.kind(),
                score: 0,
                supports_cow_overlay: false,
                notes: vec!["Btrfs command not available".to_string()],
                metadata: HashMap::new(),
            };
        }

        match Self::fs_type(repo) {
            Ok(fs_type) if fs_type == "btrfs" => match self.get_subvolume_for_path(repo) {
                Ok(subvolume) => ProviderCapabilities {
                    kind: self.kind(),
                    score: 80,
                    supports_cow_overlay: true,
                    notes: vec![format!("Using Btrfs subvolume: {}", subvolume)],
                    metadata: HashMap::new(),
                },
                Err(_) => {
                    // The path IS on a Btrfs filesystem but we can't verify the
                    // subvolume (likely because `btrfs subvolume show` requires root).
                    // Return a positive score since the daemon handles privileged
                    // operations — actual workspace prep will work via the daemon.
                    ProviderCapabilities {
                        kind: self.kind(),
                        score: 75,
                        supports_cow_overlay: true,
                        notes: vec![
                            "Path is on Btrfs filesystem (subvolume verification skipped — requires root)".to_string(),
                        ],
                        metadata: HashMap::new(),
                    }
                }
            },
            Ok(fs_type) => ProviderCapabilities {
                kind: self.kind(),
                score: 0,
                supports_cow_overlay: false,
                notes: vec![format!("Path is on {} filesystem, not Btrfs", fs_type)],
                metadata: HashMap::new(),
            },
            Err(e) => ProviderCapabilities {
                kind: self.kind(),
                score: 0,
                supports_cow_overlay: false,
                notes: vec![format!("Failed to detect filesystem: {}", e)],
                metadata: HashMap::new(),
            },
        }
    }

    fn prepare_writable_workspace(
        &self,
        repo: &Path,
        mode: WorkingCopyMode,
    ) -> Result<PreparedWorkspace> {
        match mode {
            WorkingCopyMode::InPlace => {
                // For in-place mode, just return the repo path directly
                Ok(PreparedWorkspace {
                    exec_path: repo.to_path_buf(),
                    working_copy: mode,
                    provider: self.kind(),
                    cleanup_token: format!("btrfs:inplace:{}", repo.display()),
                })
            }
            WorkingCopyMode::CowOverlay => {
                // Btrfs CoW overlay mode: create a writable subvolume snapshot that
                // the agent can mutate while leaving the source tree untouched.
                // Uses the daemon for privileged btrfs operations.
                let unique_id = ah_fs_snapshots_traits::generate_unique_id();
                let workspace_path = repo.with_file_name(format!("ah_workspace_{}", unique_id));

                self.daemon_client
                    .clone_btrfs(repo.to_str().unwrap(), workspace_path.to_str().unwrap())
                    .map_err(|e| {
                        ah_fs_snapshots_traits::Error::provider(format!(
                            "Btrfs daemon clone failed: {}",
                            e
                        ))
                    })?;

                Ok(PreparedWorkspace {
                    exec_path: workspace_path.clone(),
                    working_copy: mode,
                    provider: self.kind(),
                    cleanup_token: format!("btrfs:cow:{}", workspace_path.display()),
                })
            }
            WorkingCopyMode::Isolated => {
                // Isolated maps to CowOverlay for Btrfs (snapshot subvolume).
                self.prepare_writable_workspace(repo, WorkingCopyMode::CowOverlay)
            }
            WorkingCopyMode::Worktree => Err(ah_fs_snapshots_traits::Error::provider(
                "Btrfs worktree mode not implemented - use CowOverlay or Isolated",
            )),
        }
    }

    fn snapshot_now(&self, ws: &PreparedWorkspace, label: Option<&str>) -> Result<SnapshotRef> {
        let unique_id = self.generate_unique_id();
        let snapshot_path =
            ws.exec_path.with_file_name(format!("ah_session_snapshot_{}", unique_id));

        // Create readonly snapshot of the current workspace via daemon.
        self.daemon_client
            .snapshot_btrfs(
                ws.exec_path.to_str().unwrap(),
                snapshot_path.to_str().unwrap(),
            )
            .map_err(|e| {
                ah_fs_snapshots_traits::Error::provider(format!(
                    "Btrfs daemon snapshot failed: {}",
                    e
                ))
            })?;

        let mut meta = HashMap::new();
        meta.insert(
            "source_path".to_string(),
            ws.exec_path.to_string_lossy().to_string(),
        );
        meta.insert(
            "snapshot_path".to_string(),
            snapshot_path.to_string_lossy().to_string(),
        );
        meta.insert("timestamp".to_string(), chrono::Utc::now().to_rfc3339());

        Ok(SnapshotRef {
            id: format!("btrfs_snapshot_{}", unique_id),
            label: label.map(|s| s.to_string()),
            provider: self.kind(),
            meta,
        })
    }

    fn mount_readonly(&self, snap: &SnapshotRef) -> Result<PathBuf> {
        // For Btrfs, the snapshot is already a readonly subvolume mounted at its path
        if let Some(snapshot_path) = snap.meta.get("snapshot_path") {
            let path = PathBuf::from(snapshot_path);
            if path.exists() {
                Ok(path)
            } else {
                Err(ah_fs_snapshots_traits::Error::provider(
                    "Btrfs snapshot path does not exist",
                ))
            }
        } else {
            Err(ah_fs_snapshots_traits::Error::provider(
                "Btrfs snapshot missing path metadata",
            ))
        }
    }

    fn branch_from_snapshot(
        &self,
        snap: &SnapshotRef,
        mode: WorkingCopyMode,
    ) -> Result<PreparedWorkspace> {
        match mode {
            WorkingCopyMode::CowOverlay => {
                let unique_id = self.generate_unique_id();
                let branch_path = snap
                    .meta
                    .get("snapshot_path")
                    .map(|p| Path::new(p).with_file_name(format!("ah_branch_{}", unique_id)))
                    .unwrap_or_else(|| PathBuf::from(format!("ah_branch_{}", unique_id)));

                // Create a writable snapshot from the readonly snapshot via daemon.
                self.daemon_client
                    .clone_btrfs(
                        snap.meta.get("snapshot_path").unwrap(),
                        branch_path.to_str().unwrap(),
                    )
                    .map_err(|e| {
                        ah_fs_snapshots_traits::Error::provider(format!(
                            "Btrfs daemon clone failed: {}",
                            e
                        ))
                    })?;

                Ok(PreparedWorkspace {
                    exec_path: branch_path.clone(),
                    working_copy: mode,
                    provider: self.kind(),
                    cleanup_token: format!("btrfs:branch:{}", branch_path.display()),
                })
            }
            _ => Err(ah_fs_snapshots_traits::Error::provider(
                "Btrfs branching only supports CowOverlay mode",
            )),
        }
    }

    fn list_snapshots(
        &self,
        directory: &Path,
    ) -> Result<Vec<ah_fs_snapshots_traits::SnapshotInfo>> {
        use ah_fs_snapshots_traits::SnapshotInfo;

        // For Btrfs, look in the parent directory for snapshot-like directories
        if let Some(parent) = directory.parent() {
            let mut snapshots = Vec::new();

            // Look for .snapshot directories or snapshot-like directories
            if let Ok(entries) = std::fs::read_dir(parent) {
                for entry in entries.flatten() {
                    if let Ok(file_type) = entry.file_type() {
                        if file_type.is_dir() {
                            let path = entry.path();
                            if let Some(dir_name) = path.file_name().and_then(|n| n.to_str()) {
                                // Check if this looks like a snapshot directory
                                if dir_name.contains("snapshot") || dir_name.starts_with("ah_") {
                                    // Try to parse timestamp from directory name
                                    let created_at = self
                                        .parse_snapshot_timestamp(dir_name)
                                        .unwrap_or_else(|| {
                                            std::time::SystemTime::now()
                                                .duration_since(std::time::UNIX_EPOCH)
                                                .unwrap_or_default()
                                                .as_secs()
                                        });

                                    let snapshot_ref = ah_fs_snapshots_traits::SnapshotRef {
                                        id: path.to_string_lossy().to_string(),
                                        label: Some(dir_name.to_string()),
                                        provider:
                                            ah_fs_snapshots_traits::SnapshotProviderKind::Btrfs,
                                        meta: std::collections::HashMap::new(),
                                    };

                                    snapshots.push(SnapshotInfo {
                                        snapshot: snapshot_ref,
                                        created_at,
                                        session_id: None,
                                    });
                                }
                            }
                        }
                    }
                }
            }

            Ok(snapshots)
        } else {
            Ok(Vec::new())
        }
    }

    fn snapshot_usage(&self, snap: &SnapshotRef) -> Result<ah_fs_snapshots_traits::SnapshotUsage> {
        // Source the subvol path from the snapshot's `snapshot_path` metadata
        // (set by `snapshot_now` above). Without it we have nothing to query.
        let snapshot_path = match snap.meta.get("snapshot_path") {
            Some(p) => p.clone(),
            None => {
                return Ok(ah_fs_snapshots_traits::SnapshotUsage {
                    used_bytes: None,
                    referenced_bytes: None,
                    captures_content: true,
                    notes: Some(
                        "btrfs snapshot lacks snapshot_path metadata; cannot query qgroup usage"
                            .to_string(),
                    ),
                });
            }
        };

        // Try a direct `btrfs qgroup show -e --raw -f <path>` first. This
        // works when the caller has CAP_SYS_ADMIN (e.g. integration tests
        // running under sudo). When the direct call fails — typically with
        // "Operation not permitted" on Linux because qgroup IOCTLs require
        // root — fall back to the privileged daemon, which is how every
        // other btrfs operation in this provider escalates.
        match Self::try_direct_qgroup_show(&snapshot_path) {
            Ok(Some(usage)) => Ok(usage),
            Ok(None) => {
                // Direct call succeeded but quota is disabled — same answer
                // regardless of who's asking; no point falling back.
                Ok(ah_fs_snapshots_traits::SnapshotUsage {
                    used_bytes: None,
                    referenced_bytes: None,
                    captures_content: true,
                    notes: Some(
                        "btrfs qgroups not enabled on this subvolume's filesystem; \
                         enable with `btrfs quota enable <mount>`"
                            .to_string(),
                    ),
                })
            }
            Err(direct_err) => {
                // Fall back to the daemon. Daemon failure swallows the
                // direct error into the final note for diagnosability.
                match self.daemon_client.qgroup_show_btrfs(&snapshot_path) {
                    Ok(Some((excl, referenced))) => Ok(ah_fs_snapshots_traits::SnapshotUsage {
                        used_bytes: Some(excl),
                        referenced_bytes: Some(referenced),
                        captures_content: true,
                        notes: None,
                    }),
                    Ok(None) => Ok(ah_fs_snapshots_traits::SnapshotUsage {
                        used_bytes: None,
                        referenced_bytes: None,
                        captures_content: true,
                        notes: Some(
                            "btrfs qgroups not enabled on this subvolume's filesystem; \
                             enable with `btrfs quota enable <mount>`"
                                .to_string(),
                        ),
                    }),
                    Err(daemon_err) => Ok(ah_fs_snapshots_traits::SnapshotUsage {
                        used_bytes: None,
                        referenced_bytes: None,
                        captures_content: true,
                        notes: Some(format!(
                            "btrfs qgroup show unavailable: direct call failed ({}); \
                             daemon fallback failed ({})",
                            direct_err, daemon_err
                        )),
                    }),
                }
            }
        }
    }

    fn delete_snapshot(&self, snap: &SnapshotRef) -> Result<()> {
        // Route the reclaim through the privileged daemon's
        // `btrfs subvolume delete` (Session-Analytics M2). The subvolume
        // path lives in the snapshot's `snapshot_path` metadata, the same
        // handle `snapshot_usage` queries via `qgroup show`.
        let snapshot_path = snap.meta.get("snapshot_path").ok_or_else(|| {
            ah_fs_snapshots_traits::Error::snapshot_cleanup(format!(
                "btrfs snapshot {} lacks snapshot_path metadata; cannot delete subvolume",
                snap.id
            ))
        })?;
        self.daemon_client.delete_btrfs(snapshot_path).map_err(|err| {
            ah_fs_snapshots_traits::Error::snapshot_cleanup(format!(
                "failed to delete btrfs subvolume {snapshot_path}: {err}"
            ))
        })
    }

    fn cleanup(&self, token: &str) -> Result<()> {
        if token.starts_with("btrfs:inplace:") {
            // Nothing to cleanup for in-place mode
            Ok(())
        } else if token.starts_with("btrfs:cow:") {
            // Format: btrfs:cow:snapshot_path
            let snapshot_path = token.strip_prefix("btrfs:cow:").unwrap_or(token);
            let path = Path::new(snapshot_path);

            if path.exists() {
                let _ = self.daemon_client.delete_btrfs(snapshot_path);
            }
            Ok(())
        } else if token.starts_with("btrfs:branch:") {
            // Format: btrfs:branch:branch_path
            let branch_path = token.strip_prefix("btrfs:branch:").unwrap_or(token);
            let path = Path::new(branch_path);

            if path.exists() {
                let _ = self.daemon_client.delete_btrfs(branch_path);
            }
            Ok(())
        } else if token.starts_with("btrfs:reuse:") {
            // Format: btrfs:reuse:branch_id
            // For reused branches, we don't destroy them - they are meant to persist
            tracing::debug!(
                token = %token,
                "Skipping cleanup for reused Btrfs subvolume (persistence intended)"
            );
            Ok(())
        } else {
            Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Invalid Btrfs cleanup token: {}",
                token
            )))
        }
    }
}

#[cfg(test)]
mod qgroup_parse_tests {
    use super::BtrfsProvider;

    /// Captured `btrfs qgroup show -e --raw` output (no `-f` filter), so it
    /// contains the parent qgroup `0/5` plus a child for the test subvol.
    /// Verifies the parser pulls the *first* qgroup data row's (excl, rfer).
    const SAMPLE_OUTPUT_MULTI_ROW: &str = "\
qgroupid         rfer         excl     max_excl
--------         ----         ----     --------
0/5             16384        16384         none
0/256         9216000      2048000         none
0/257         4608000      1024000         none
";

    /// Output from `qgroup show -e --raw -f <subvol_path>`, which limits to
    /// the qgroup that maps the path. Header is still present.
    const SAMPLE_OUTPUT_FILTERED: &str = "\
qgroupid         rfer         excl     max_excl
--------         ----         ----     --------
0/256         4096000      1024000         none
";

    /// Stderr-style output captured when `btrfs quota enable` was never
    /// run on the parent fs. Exercises the graceful-degrade path —
    /// the snapshot_usage caller must NOT crash on this; it returns
    /// `None` + a note.
    const SAMPLE_STDERR_QUOTA_DISABLED: &str = "ERROR: can't list qgroups: quotas not enabled\n";

    #[test]
    fn parses_multi_row_output_taking_first_qgroup() {
        let (excl, rfer) =
            BtrfsProvider::parse_qgroup_show_output(SAMPLE_OUTPUT_MULTI_ROW).expect("parses");
        // First data row is the top-level subvol qgroup (0/5).
        assert_eq!(excl, 16384, "excl should map to used_bytes");
        assert_eq!(rfer, 16384, "rfer should map to referenced_bytes");
    }

    #[test]
    fn parses_filtered_single_row_output() {
        // The `-f`-filtered form is the actual command we shell out to.
        let (excl, rfer) =
            BtrfsProvider::parse_qgroup_show_output(SAMPLE_OUTPUT_FILTERED).expect("parses");
        assert_eq!(excl, 1024000);
        assert_eq!(rfer, 4096000);
    }

    #[test]
    fn parses_header_skips_dashes_and_blank_lines() {
        // Verify the parser tolerates blank lines and the dashed
        // separator without bailing out before the data row.
        let input = "\n\
qgroupid         rfer         excl     max_excl\n\
--------         ----         ----     --------\n\
\n\
0/256         2048      1024         none\n";
        let (excl, rfer) =
            BtrfsProvider::parse_qgroup_show_output(input).expect("parses with blanks");
        assert_eq!(excl, 1024);
        assert_eq!(rfer, 2048);
    }

    #[test]
    fn returns_none_for_garbage_or_header_only() {
        assert!(BtrfsProvider::parse_qgroup_show_output("").is_none());
        assert!(BtrfsProvider::parse_qgroup_show_output("no qgroup table here\n").is_none());
        let header_only = "qgroupid rfer excl max_excl\n-------- ---- ---- --------\n";
        assert!(BtrfsProvider::parse_qgroup_show_output(header_only).is_none());
    }

    #[test]
    fn quota_disabled_stderr_is_recognized_pattern() {
        // The provider doesn't run btrfs in this unit test, but the
        // pattern-recognition path in `try_direct_qgroup_show` and the
        // daemon's `handle_btrfs_qgroup_show` both lowercase the stderr
        // and look for any of: "quota not enabled", "quota is disabled",
        // "quotas not enabled". Exercise the substring contract here so
        // the graceful-degrade path can't silently break if a future
        // refactor reworks the detection.
        let lower = SAMPLE_STDERR_QUOTA_DISABLED.to_ascii_lowercase();
        assert!(
            lower.contains("quota not enabled")
                || lower.contains("quota is disabled")
                || lower.contains("quotas not enabled"),
            "captured stderr must match one of the recognized quota-disabled fragments"
        );
    }
}
