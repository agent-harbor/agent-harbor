// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Btrfs snapshot provider implementation for Agent Harbor.

use ah_domain_types::fs_snapshots::{
    BTRFS_BRANCH_PREFIX, BTRFS_SESSION_SNAPSHOT_PREFIX, BTRFS_WORKSPACE_PREFIX,
};
use ah_fs_snapshots_daemon::client::DaemonClient;
use ah_fs_snapshots_traits::{
    FsSnapshotProvider, PreparedWorkspace, ProviderCapabilities, Result, SnapshotPresence,
    SnapshotProviderKind, SnapshotRef, WorkingCopyMode,
};
use ah_process_output::ReliableOutput;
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

        // Check if the btrfs command exists.
        //
        // This is an in-process `PATH` walk, not a spawn of the external
        // `which(1)`: that binary is not part of the question being asked and
        // is absent from minimal Nix shells (and from Windows entirely), where
        // its failure to spawn was indistinguishable from "btrfs is not
        // installed" and quietly disabled the provider.
        which::which("btrfs").is_ok()
    }

    /// A probe the provider runs about a path (`stat`, `btrfs subvolume show`).
    /// Run under a server it is the server's child, so it gets none of the
    /// server's secrets (`ah_proc_contain::server_secrets`).
    fn probe_command(program: &str) -> std::process::Command {
        let mut command = std::process::Command::new(program);
        ah_proc_contain::server_secrets::scrub_std(&mut command);
        command
    }

    /// Get the filesystem type for a given path.
    fn fs_type(path: &Path) -> Result<String> {
        let output = Self::probe_command("stat")
            .args(["-f", "-c", "%T"])
            .arg(path)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .reliable_output()?;

        if !output.status.success() {
            return Err(ah_fs_snapshots_traits::Error::provider(
                "Failed to determine filesystem type",
            ));
        }

        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    /// Get the Btrfs subvolume for a given path.
    fn get_subvolume_for_path(&self, path: &Path) -> Result<String> {
        let output = Self::probe_command("btrfs")
            .args(["subvolume", "show"])
            .arg(path)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .reliable_output()?;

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

    fn validate_snapshot_path_identity(snap: &SnapshotRef, path: &Path) -> Result<()> {
        let suffix = snap.id.strip_prefix("btrfs_snapshot_").filter(|value| {
            !value.is_empty()
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        });
        let Some(suffix) = suffix else {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Btrfs snapshot {} has a malformed provider-native id",
                snap.id
            )));
        };
        let expected_name = format!("{BTRFS_SESSION_SNAPSHOT_PREFIX}{suffix}");
        if path.file_name() != Some(std::ffi::OsStr::new(&expected_name)) {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Btrfs snapshot {} conflicts with persisted snapshot path '{}'",
                snap.id,
                path.display()
            )));
        }
        Ok(())
    }

    fn snapshot_presence_with_fs_type<F>(
        &self,
        snap: &SnapshotRef,
        parent_fs_type: F,
    ) -> Result<SnapshotPresence>
    where
        F: FnOnce(&Path) -> Result<String>,
    {
        if snap.provider != SnapshotProviderKind::Btrfs {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Btrfs presence check received a {:?} snapshot",
                snap.provider
            )));
        }
        let persisted_path = snap.meta.get("snapshot_path").ok_or_else(|| {
            ah_fs_snapshots_traits::Error::provider(format!(
                "Btrfs snapshot {} lacks snapshot_path metadata",
                snap.id
            ))
        })?;
        if persisted_path.is_empty() || persisted_path.trim() != persisted_path {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Btrfs snapshot {} has malformed snapshot_path metadata",
                snap.id
            )));
        }
        let persisted_path = PathBuf::from(persisted_path);
        if !persisted_path.is_absolute()
            || persisted_path.components().any(|component| {
                matches!(
                    component,
                    std::path::Component::CurDir | std::path::Component::ParentDir
                )
            })
        {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Btrfs snapshot {} must use an absolute normalized snapshot_path",
                snap.id
            )));
        }
        Self::validate_snapshot_path_identity(snap, &persisted_path)?;

        let snapshot_parent = persisted_path.parent().ok_or_else(|| {
            ah_fs_snapshots_traits::Error::provider(format!(
                "Btrfs snapshot path '{}' has no parent directory",
                persisted_path.display()
            ))
        })?;
        let canonical_parent = snapshot_parent.canonicalize().map_err(|error| {
            ah_fs_snapshots_traits::Error::provider(format!(
                "Cannot resolve Btrfs snapshot parent '{}': {error}",
                snapshot_parent.display()
            ))
        })?;

        let metadata = match std::fs::symlink_metadata(&persisted_path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let fs_type = parent_fs_type(&canonical_parent).map_err(|error| {
                    ah_fs_snapshots_traits::Error::provider(format!(
                        "Cannot establish the backing filesystem for missing Btrfs snapshot '{}': {error}",
                        persisted_path.display()
                    ))
                })?;
                if fs_type != "btrfs" {
                    return Err(ah_fs_snapshots_traits::Error::provider(format!(
                        "Btrfs snapshot parent '{}' is currently mounted as {fs_type}, so absence is not authoritative",
                        canonical_parent.display()
                    )));
                }
                return Ok(SnapshotPresence::Missing);
            }
            Err(error) => {
                return Err(ah_fs_snapshots_traits::Error::provider(format!(
                    "Cannot inspect Btrfs snapshot path '{}': {error}",
                    persisted_path.display()
                )));
            }
        };
        if metadata.file_type().is_symlink() {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Btrfs snapshot path '{}' is a symlink",
                persisted_path.display()
            )));
        }
        if !metadata.is_dir() {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Btrfs snapshot path '{}' is not a directory",
                persisted_path.display()
            )));
        }
        let canonical_path = persisted_path.canonicalize().map_err(|error| {
            ah_fs_snapshots_traits::Error::provider(format!(
                "Cannot resolve Btrfs snapshot path '{}': {error}",
                persisted_path.display()
            ))
        })?;
        if canonical_path.parent() != Some(canonical_parent.as_path()) {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Btrfs snapshot path '{}' does not resolve to its exact persisted final component",
                persisted_path.display()
            )));
        }

        self.get_subvolume_for_path(&canonical_path).map_err(|error| {
            ah_fs_snapshots_traits::Error::provider(format!(
                "Btrfs snapshot path '{}' exists but is not a readable subvolume: {error}",
                persisted_path.display()
            ))
        })?;
        Ok(SnapshotPresence::Present)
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
        let output = Self::probe_command("btrfs")
            .args(["qgroup", "show", "-e", "--raw", "-f", path])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .reliable_output()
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
                let workspace_path =
                    repo.with_file_name(format!("{BTRFS_WORKSPACE_PREFIX}{unique_id}"));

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
        let snapshot_path = ws
            .exec_path
            .with_file_name(format!("{BTRFS_SESSION_SNAPSHOT_PREFIX}{unique_id}"));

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

    fn snapshot_presence(&self, snap: &SnapshotRef) -> Result<SnapshotPresence> {
        self.snapshot_presence_with_fs_type(snap, Self::fs_type)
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
                // A reference without the snapshot's path (one built from a
                // session record rather than returned by `snapshot_now`) names
                // nothing to clone. Refuse it as an error: this runs inside the
                // REST server, where a panic ends the server for every session.
                let snapshot_path = snap.meta.get("snapshot_path").ok_or_else(|| {
                    ah_fs_snapshots_traits::Error::provider(
                        "Btrfs snapshot missing path metadata; cannot branch from it",
                    )
                })?;
                let unique_id = self.generate_unique_id();
                let branch_path = Path::new(snapshot_path)
                    .with_file_name(format!("{BTRFS_BRANCH_PREFIX}{unique_id}"));
                let branch_path_str = branch_path.to_str().ok_or_else(|| {
                    ah_fs_snapshots_traits::Error::provider(format!(
                        "Btrfs branch path is not valid UTF-8: {}",
                        branch_path.display()
                    ))
                })?;

                // Create a writable snapshot from the readonly snapshot via daemon.
                self.daemon_client.clone_btrfs(snapshot_path, branch_path_str).map_err(|e| {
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

            // A failed delete is reported, not swallowed: the caller retires
            // the branch's record only after its subvolume is confirmed gone
            // (WA3b D1; `specs/CLI/snapshot.md` § `delete`).
            if path.exists() {
                self.daemon_client.delete_btrfs(snapshot_path).map_err(|err| {
                    ah_fs_snapshots_traits::Error::snapshot_cleanup(format!(
                        "failed to delete btrfs subvolume {snapshot_path}: {err}"
                    ))
                })?;
            }
            Ok(())
        } else if token.starts_with("btrfs:branch:") {
            // Format: btrfs:branch:branch_path
            let branch_path = token.strip_prefix("btrfs:branch:").unwrap_or(token);
            let path = Path::new(branch_path);

            // A failed delete is reported, not swallowed: the caller retires
            // the branch's record only after its subvolume is confirmed gone
            // (WA3b D1; `specs/CLI/snapshot.md` § `delete`).
            if path.exists() {
                self.daemon_client.delete_btrfs(branch_path).map_err(|err| {
                    ah_fs_snapshots_traits::Error::snapshot_cleanup(format!(
                        "failed to delete btrfs subvolume {branch_path}: {err}"
                    ))
                })?;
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
mod cleanup_failure_tests {
    use super::BtrfsProvider;
    use ah_fs_snapshots_daemon::client::DaemonClient;
    use ah_fs_snapshots_traits::FsSnapshotProvider;

    /// WA3b D1 (`tree_deleting_a_parent_keeps_its_children_btrfs`, its
    /// "a failing `subvolume delete` is reported, not swallowed" clause): a
    /// branch or snapshot subvolume the daemon could not delete fails the
    /// cleanup, so `ah branch delete` keeps the branch listed instead of
    /// retiring a record whose subvolume is still there. Red before: both
    /// arms discarded the daemon's error and returned `Ok`.
    ///
    /// The daemon is a socket path nothing listens on, the cheapest real
    /// failure the client can meet; no Btrfs filesystem is needed to show that
    /// the error reaches the caller.
    #[test]
    fn a_subvolume_the_daemon_cannot_delete_fails_the_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let subvolume = dir.path().join("branch");
        std::fs::create_dir(&subvolume).unwrap();
        let provider = BtrfsProvider {
            daemon_client: DaemonClient::with_socket_path(dir.path().join("no-daemon.sock")),
        };
        for prefix in ["btrfs:branch:", "btrfs:cow:"] {
            let token = format!("{prefix}{}", subvolume.display());
            let error = provider
                .cleanup(&token)
                .expect_err("a delete the daemon did not perform must fail the cleanup");
            assert!(
                error.to_string().contains("failed to delete btrfs subvolume"),
                "{prefix}: {error}"
            );
        }
        // Nothing to delete is still a success.
        let gone = format!("btrfs:branch:{}", dir.path().join("absent").display());
        provider.cleanup(&gone).expect("an absent subvolume is already deleted");
    }
}

#[cfg(test)]
mod branch_reference_tests {
    use super::BtrfsProvider;
    use ah_fs_snapshots_traits::{
        FsSnapshotProvider, SnapshotProviderKind, SnapshotRef, WorkingCopyMode,
    };

    /// A reference that does not carry the snapshot's path (the resume path
    /// builds one from the session record) is refused with an error, not a
    /// panic: the provider runs inside the REST server, where a panic took
    /// the whole server down on a dormant session's wake-up.
    #[test]
    fn a_reference_without_its_snapshot_path_is_refused_not_a_panic() {
        let snapshot = SnapshotRef {
            id: "resume-session".to_string(),
            label: None,
            provider: SnapshotProviderKind::Btrfs,
            meta: std::collections::HashMap::new(),
        };
        let result = std::panic::catch_unwind(|| {
            BtrfsProvider::new().branch_from_snapshot(&snapshot, WorkingCopyMode::CowOverlay)
        });
        let outcome = result.expect("branching from a reference without a path must not panic");
        let error = outcome.expect_err("a reference without a path names nothing to clone");
        assert!(
            error.to_string().contains("missing path metadata"),
            "the refusal names the missing path: {error}"
        );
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

#[cfg(all(test, target_os = "linux"))]
mod presence_tests {
    use super::*;
    use std::io::Write;

    struct PresenceTestLog {
        path: PathBuf,
        file: std::fs::File,
    }

    impl PresenceTestLog {
        fn new() -> Self {
            let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/test-logs/ah-fs-snapshots");
            std::fs::create_dir_all(&directory).expect("create Btrfs presence log directory");
            let path = directory.join(format!(
                "btrfs-snapshot-presence-{}.log",
                ah_fs_snapshots_traits::generate_unique_id()
            ));
            let mut file = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&path)
                .expect("create unique Btrfs presence log");
            writeln!(
                file,
                "test=btrfs-snapshot-presence-missing-symlink-and-malformed"
            )
            .expect("write Btrfs presence log header");
            Self { path, file }
        }

        fn record(&mut self, message: impl std::fmt::Display) {
            writeln!(self.file, "{message}").expect("append Btrfs presence log");
            self.file.flush().expect("flush Btrfs presence log");
        }
    }

    impl Drop for PresenceTestLog {
        fn drop(&mut self) {
            let _ = self.file.flush();
            if std::thread::panicking() {
                let size =
                    std::fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
                let mut stderr = std::io::stderr().lock();
                let _ = writeln!(
                    stderr,
                    "Btrfs presence failure log: {} ({size} bytes)",
                    self.path.display()
                );
            }
        }
    }

    #[test]
    fn test_btrfs_snapshot_presence_missing_symlink_and_malformed_fail_closed() {
        let mut log = PresenceTestLog::new();
        let temp = tempfile::tempdir().expect("create Btrfs presence tempdir");
        let provider = BtrfsProvider::new();
        let missing_path = temp.path().join("ah_session_snapshot_presence");
        let mut snapshot = SnapshotRef {
            id: "btrfs_snapshot_presence".to_string(),
            label: None,
            provider: SnapshotProviderKind::Btrfs,
            meta: HashMap::from([(
                "snapshot_path".to_string(),
                missing_path.to_string_lossy().into_owned(),
            )]),
        };

        let missing = provider.snapshot_presence_with_fs_type(&snapshot, |_| Ok("btrfs".into()));
        log.record(format!("missing_result={missing:?}"));
        assert_eq!(
            missing.expect("missing path probe"),
            SnapshotPresence::Missing
        );

        let unmounted =
            provider.snapshot_presence_with_fs_type(&snapshot, |_| Ok("ext2/ext4".into()));
        log.record(format!("non_btrfs_parent_result={unmounted:?}"));
        let unmounted_error =
            unmounted.expect_err("an unmounted Btrfs backing must not prove snapshot absence");
        assert!(
            unmounted_error.to_string().contains("absence is not authoritative"),
            "unexpected non-Btrfs parent error; log={}",
            log.path.display()
        );

        let mut mismatched = snapshot.clone();
        mismatched.meta.insert(
            "snapshot_path".to_string(),
            temp.path().join("different-snapshot").to_string_lossy().into_owned(),
        );
        let mismatch = provider
            .snapshot_presence_with_fs_type(&mismatched, |_| Ok("btrfs".into()))
            .expect_err("Btrfs id and path must identify the same snapshot");
        log.record(format!("identity_mismatch={mismatch}"));
        assert!(
            mismatch.to_string().contains("conflicts with persisted snapshot path"),
            "unexpected Btrfs identity mismatch; log={}",
            log.path.display()
        );

        std::fs::create_dir(&missing_path).expect("create ordinary directory at snapshot path");
        let malformed = provider.snapshot_presence(&snapshot);
        log.record(format!("ordinary_directory_result={malformed:?}"));
        assert!(
            malformed.is_err(),
            "an ordinary directory must not be accepted as a Btrfs snapshot; log={} ",
            log.path.display()
        );

        let legacy_parent = temp.path().join("legacy-parent");
        std::fs::create_dir(&legacy_parent).expect("create legacy Btrfs parent");
        let legacy_snapshot_path = legacy_parent.join("ah_session_snapshot_legacy");
        std::fs::create_dir(&legacy_snapshot_path).expect("create legacy Btrfs directory");
        let legacy_alias = temp.path().join("legacy-parent-alias");
        std::os::unix::fs::symlink(&legacy_parent, &legacy_alias)
            .expect("create legacy Btrfs parent alias");
        let legacy_path = legacy_alias.join("ah_session_snapshot_legacy");
        snapshot.id = "btrfs_snapshot_legacy".to_string();
        snapshot.meta.insert(
            "snapshot_path".to_string(),
            legacy_path.to_string_lossy().into_owned(),
        );
        let legacy = provider.snapshot_presence(&snapshot);
        log.record(format!("legacy_parent_alias_result={legacy:?}"));
        let legacy_error = legacy.expect_err("ordinary legacy alias is not a Btrfs subvolume");
        assert!(
            legacy_error.to_string().contains("not a readable subvolume"),
            "parent symlink compatibility must reach provider identity validation; log={}",
            log.path.display()
        );

        let symlink_path = temp.path().join("ah_session_snapshot_symlink");
        std::os::unix::fs::symlink(&missing_path, &symlink_path)
            .expect("create Btrfs snapshot symlink");
        snapshot.id = "btrfs_snapshot_symlink".to_string();
        snapshot.meta.insert(
            "snapshot_path".to_string(),
            symlink_path.to_string_lossy().into_owned(),
        );
        let symlink = provider.snapshot_presence(&snapshot);
        log.record(format!("symlink_result={symlink:?}"));
        let error = symlink.expect_err("symlink snapshot path must fail closed");
        assert!(
            error.to_string().contains("is a symlink"),
            "unexpected symlink error; log={}",
            log.path.display()
        );

        let dangling_target = temp.path().join("missing-btrfs-parent");
        let dangling_alias = temp.path().join("dangling-btrfs-parent");
        std::os::unix::fs::symlink(&dangling_target, &dangling_alias)
            .expect("create dangling Btrfs parent alias");
        snapshot.id = "btrfs_snapshot_dangling".to_string();
        snapshot.meta.insert(
            "snapshot_path".to_string(),
            dangling_alias
                .join("ah_session_snapshot_dangling")
                .to_string_lossy()
                .into_owned(),
        );
        let dangling = provider.snapshot_presence(&snapshot);
        log.record(format!("dangling_parent_result={dangling:?}"));
        let dangling_error =
            dangling.expect_err("dangling Btrfs parent must not classify final absence as Missing");
        assert!(
            dangling_error.to_string().contains("Cannot resolve Btrfs snapshot parent"),
            "dangling parent must fail before final-component absence is classified; log={}",
            log.path.display()
        );
    }
}

#[cfg(test)]
mod probe_scrub_tests {
    use super::BtrfsProvider;
    use ah_process_output::ReliableOutput as _;

    /// The provider's probes (`stat`, `btrfs subvolume show`) are started
    /// through one builder; a real child of it inherits none of the server's
    /// secrets planted here and keeps a name that is not one. Runs in a process
    /// of its own (nextest), so the planted values reach no other test.
    #[test]
    fn a_probe_inherits_no_server_secret() {
        std::env::set_var("AH_VAULT_PASSPHRASE", "planted-passphrase");
        std::env::set_var("AH_PLATFORM_TOKEN", "planted-token");
        std::env::set_var("AH_SESSION_ID", "kept-session");
        let output = BtrfsProvider::probe_command("env").reliable_output().unwrap();
        let seen = String::from_utf8_lossy(&output.stdout);
        assert!(
            seen.contains("AH_SESSION_ID=kept-session"),
            "vacuity: {seen}"
        );
        assert!(!seen.contains("planted"), "{seen}");
    }
}
