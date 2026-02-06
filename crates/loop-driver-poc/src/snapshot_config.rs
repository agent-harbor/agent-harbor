// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Filesystem snapshot configuration for loop-driver-poc.
//!
//! This module provides configuration types and helpers for integrating
//! filesystem snapshots at tool boundaries. It bridges the CLI arguments
//! to the ah-fs-snapshots providers.
//!
//! # Snapshot Creation Policy
//!
//! Following the Agent-Time-Travel spec, snapshots are created:
//! - Before each terminal command execution (at tool boundaries)
//! - With max frequency controls to avoid thrashing during rapid events
//! - Provider preference: ZFS -> Btrfs -> AgentFS -> Git
//!
//! # Example
//!
//! ```no_run
//! use loop_driver_poc::snapshot_config::{SnapshotConfig, SnapshotManager};
//! use ah_fs_snapshots_traits::SnapshotProviderKind;
//! use std::path::PathBuf;
//!
//! let config = SnapshotConfig {
//!     provider: SnapshotProviderKind::Auto,
//!     workspace_path: PathBuf::from("/workspace"),
//!     min_interval_ms: 500,
//!     enabled: true,
//! };
//!
//! let manager = SnapshotManager::new(config).unwrap();
//! // manager.create_snapshot("before-command").await?;
//! ```

use ah_fs_snapshots_traits::{
    FsSnapshotProvider, PreparedWorkspace, SnapshotProviderKind, SnapshotRef, WorkingCopyMode,
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use tracing::{debug, info};

/// Configuration for filesystem snapshots in loop-driver-poc.
#[derive(Debug, Clone)]
pub struct SnapshotConfig {
    /// The snapshot provider to use.
    pub provider: SnapshotProviderKind,

    /// Workspace path to snapshot.
    pub workspace_path: PathBuf,

    /// Minimum interval between snapshots in milliseconds.
    /// Prevents thrashing during rapid command execution.
    pub min_interval_ms: u64,

    /// Whether snapshots are enabled.
    pub enabled: bool,
}

impl SnapshotConfig {
    /// Create a new snapshot configuration.
    pub fn new(provider: SnapshotProviderKind, workspace_path: PathBuf) -> Self {
        let enabled = !matches!(provider, SnapshotProviderKind::Disable);
        Self {
            provider,
            workspace_path,
            min_interval_ms: 500, // Default 500ms interval
            enabled,
        }
    }

    /// Create a disabled snapshot configuration.
    pub fn disabled() -> Self {
        Self {
            provider: SnapshotProviderKind::Disable,
            workspace_path: PathBuf::new(),
            min_interval_ms: 500,
            enabled: false,
        }
    }

    /// Set the minimum interval between snapshots.
    pub fn with_min_interval_ms(mut self, ms: u64) -> Self {
        self.min_interval_ms = ms;
        self
    }
}

/// Record of a snapshot taken during execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotRecord {
    /// Unique snapshot identifier from the provider.
    pub id: String,

    /// Human-readable label for this snapshot.
    pub label: String,

    /// Provider kind that created this snapshot.
    pub provider: String,

    /// Provider-specific metadata required to restore/mount this snapshot.
    ///
    /// This is persisted so that a later restore can reconstruct a complete `SnapshotRef`.
    #[serde(default)]
    #[serde(skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub meta: std::collections::HashMap<String, String>,

    /// Unix timestamp when snapshot was created (milliseconds).
    pub timestamp_ms: u64,

    /// The command that triggered this snapshot (if any).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,

    /// Sequence number within the session.
    pub sequence: u32,

    /// Provider-specific metadata needed for restore operations.
    /// This preserves information like ZFS dataset names, Git shadow repos, etc.
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub meta: std::collections::HashMap<String, String>,
}

fn parse_provider_kind(value: &str) -> Option<SnapshotProviderKind> {
    match value.trim() {
        "Auto" => Some(SnapshotProviderKind::Auto),
        "Zfs" => Some(SnapshotProviderKind::Zfs),
        "Btrfs" => Some(SnapshotProviderKind::Btrfs),
        "AgentFs" => Some(SnapshotProviderKind::AgentFs),
        "Git" => Some(SnapshotProviderKind::Git),
        "Disable" => Some(SnapshotProviderKind::Disable),
        _ => None,
    }
}

/// Manages filesystem snapshots at tool boundaries.
///
/// This manager handles:
/// - Provider selection and initialization
/// - Snapshot creation with rate limiting
/// - Snapshot tracking for evidence collection
/// - Workspace restoration from snapshots
pub struct SnapshotManager {
    /// Configuration for this manager.
    config: SnapshotConfig,

    /// The underlying snapshot provider (None if disabled or not available).
    provider: Option<Arc<dyn FsSnapshotProvider>>,

    /// Prepared workspace for snapshotting.
    workspace: Option<PreparedWorkspace>,

    /// Last snapshot timestamp for rate limiting.
    last_snapshot_time: Mutex<Option<Instant>>,

    /// Sequence counter for snapshots.
    sequence: Mutex<u32>,

    /// All snapshots taken during this session.
    snapshots: Mutex<Vec<SnapshotRecord>>,
}

impl SnapshotManager {
    /// Create a new snapshot manager with the given configuration.
    ///
    /// If the configuration specifies a disabled provider, this returns
    /// a manager that does nothing on snapshot requests.
    ///
    /// # Arguments
    ///
    /// * `config` - Snapshot configuration
    ///
    /// # Returns
    ///
    /// A new snapshot manager, or an error if the provider cannot be initialized.
    pub fn new(config: SnapshotConfig) -> Result<Self> {
        if !config.enabled {
            debug!("Snapshot manager created in disabled mode");
            return Ok(Self {
                config,
                provider: None,
                workspace: None,
                last_snapshot_time: Mutex::new(None),
                sequence: Mutex::new(0),
                snapshots: Mutex::new(Vec::new()),
            });
        }

        // Detect and initialize the provider
        let (provider, workspace) = Self::init_provider(&config.provider, &config.workspace_path)?;

        info!(
            provider = ?config.provider,
            workspace = %config.workspace_path.display(),
            "Snapshot manager initialized"
        );

        Ok(Self {
            config,
            provider: Some(provider),
            workspace: Some(workspace),
            last_snapshot_time: Mutex::new(None),
            sequence: Mutex::new(0),
            snapshots: Mutex::new(Vec::new()),
        })
    }

    /// Initialize the snapshot provider based on the configuration.
    ///
    /// This uses the ah-fs-snapshots provider_for function for auto-detection.
    /// For specific provider kinds, we still use provider_for which will auto-detect
    /// the best available provider - if the user requested a specific provider that
    /// isn't available, this will fail gracefully.
    fn init_provider(
        provider_kind: &SnapshotProviderKind,
        workspace_path: &Path,
    ) -> Result<(Arc<dyn FsSnapshotProvider>, PreparedWorkspace)> {
        // For all provider kinds except Disable, we use provider_for which auto-detects
        // the best available provider. If a specific provider was requested but isn't
        // available, the capabilities check will ensure we use it or error.
        let provider: Box<dyn FsSnapshotProvider> = match provider_kind {
            SnapshotProviderKind::Auto => ah_fs_snapshots::provider_for(workspace_path)
                .with_context(|| {
                    format!(
                        "Failed to auto-detect snapshot provider for {}",
                        workspace_path.display()
                    )
                })?,
            SnapshotProviderKind::Zfs
            | SnapshotProviderKind::Btrfs
            | SnapshotProviderKind::AgentFs
            | SnapshotProviderKind::Git => {
                // For specific providers, we still use provider_for which will return
                // the best matching provider. We then check if it matches the requested kind.
                let detected =
                    ah_fs_snapshots::provider_for(workspace_path).with_context(|| {
                        format!(
                            "Failed to detect snapshot provider for {}",
                            workspace_path.display()
                        )
                    })?;

                // Verify the detected provider matches the requested kind
                let detected_kind = detected.kind();
                if detected_kind != *provider_kind {
                    anyhow::bail!(
                        "Requested {:?} provider but detected {:?}. \
                        The requested provider may not be available on this filesystem.",
                        provider_kind,
                        detected_kind
                    );
                }
                detected
            }
            SnapshotProviderKind::Disable => {
                anyhow::bail!("Cannot initialize disabled provider");
            }
        };

        // Prepare the workspace for snapshotting
        // We use InPlace mode since we're snapshotting an existing workspace
        let workspace = provider
            .prepare_writable_workspace(workspace_path, WorkingCopyMode::InPlace)
            .with_context(|| {
                format!(
                    "Failed to prepare workspace for snapshotting: {}",
                    workspace_path.display()
                )
            })?;

        Ok((Arc::from(provider), workspace))
    }

    /// Check if snapshots are enabled.
    pub fn is_enabled(&self) -> bool {
        self.config.enabled && self.provider.is_some()
    }

    /// Get the provider kind being used.
    pub fn provider_kind(&self) -> SnapshotProviderKind {
        self.config.provider.clone()
    }

    /// Create a snapshot if rate limiting allows.
    ///
    /// This method respects the minimum interval between snapshots to
    /// prevent thrashing during rapid command execution.
    ///
    /// # Arguments
    ///
    /// * `label` - Human-readable label for the snapshot
    /// * `command` - Optional command that triggered this snapshot
    ///
    /// # Returns
    ///
    /// The snapshot record if created, None if rate-limited or disabled.
    pub async fn create_snapshot(
        &self,
        label: &str,
        command: Option<&str>,
    ) -> Result<Option<SnapshotRecord>> {
        if !self.is_enabled() {
            debug!("Snapshot creation skipped (disabled)");
            return Ok(None);
        }

        // Check rate limiting
        let now = Instant::now();
        let min_interval = Duration::from_millis(self.config.min_interval_ms);

        {
            let mut last_time = self.last_snapshot_time.lock().await;
            if let Some(last) = *last_time {
                if now.duration_since(last) < min_interval {
                    debug!(
                        interval_ms = self.config.min_interval_ms,
                        "Snapshot creation rate-limited"
                    );
                    return Ok(None);
                }
            }
            *last_time = Some(now);
        }

        // Get provider and workspace
        let provider = self
            .provider
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Snapshot provider not initialized"))?;
        let workspace = self
            .workspace
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Workspace not prepared for snapshotting"))?;

        // Create the snapshot
        let snapshot_ref = provider
            .snapshot_now(workspace, Some(label))
            .with_context(|| format!("Failed to create snapshot with label: {}", label))?;

        // Get sequence number
        let seq = {
            let mut seq_lock = self.sequence.lock().await;
            *seq_lock += 1;
            *seq_lock
        };

        // Create record
        let record = SnapshotRecord {
            id: snapshot_ref.id.clone(),
            label: label.to_string(),
            provider: format!("{:?}", snapshot_ref.provider),
            meta: snapshot_ref.meta.clone(),
            timestamp_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
            command: command.map(|s| s.to_string()),
            sequence: seq,
            meta: snapshot_ref.meta.clone(),
        };

        // Store in history
        {
            let mut snapshots = self.snapshots.lock().await;
            snapshots.push(record.clone());
        }

        info!(
            snapshot_id = %record.id,
            label = %record.label,
            sequence = record.sequence,
            "Created snapshot"
        );

        Ok(Some(record))
    }

    /// Get all snapshots taken during this session.
    pub async fn get_snapshots(&self) -> Vec<SnapshotRecord> {
        self.snapshots.lock().await.clone()
    }

    /// Get a specific snapshot by ID.
    pub async fn get_snapshot(&self, id: &str) -> Option<SnapshotRecord> {
        self.snapshots.lock().await.iter().find(|s| s.id == id).cloned()
    }

    /// Get the last snapshot taken.
    pub async fn get_last_snapshot(&self) -> Option<SnapshotRecord> {
        self.snapshots.lock().await.last().cloned()
    }

    /// Restore workspace to a specific snapshot.
    ///
    /// This creates a new writable branch from the snapshot, allowing
    /// the user to continue work from that point.
    ///
    /// # Arguments
    ///
    /// * `snapshot_id` - ID of the snapshot to restore from
    ///
    /// # Returns
    ///
    /// Path to the restored workspace.
    pub async fn restore_snapshot(&self, snapshot_id: &str) -> Result<PathBuf> {
        if !self.is_enabled() {
            anyhow::bail!("Snapshot restoration not available (snapshots disabled)");
        }

        let provider = self
            .provider
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Snapshot provider not initialized"))?;

        // Find the snapshot record to get provider info
        let record = self
            .get_snapshot(snapshot_id)
            .await
            .ok_or_else(|| anyhow::anyhow!("Snapshot not found: {}", snapshot_id))?;

        // Create a SnapshotRef from the record, preserving the provider-specific metadata
        let snapshot_ref = SnapshotRef {
            id: record.id.clone(),
            label: Some(record.label.clone()),
            provider: parse_provider_kind(&record.provider).unwrap_or_else(|| provider.kind()),
            meta: record.meta.clone(),
        };

        // Create a new branch from the snapshot
        let workspace = provider
            .branch_from_snapshot(&snapshot_ref, WorkingCopyMode::CowOverlay)
            .map_err(|error| {
                let mut keys: Vec<&str> = snapshot_ref.meta.keys().map(|k| k.as_str()).collect();
                keys.sort_unstable();
                anyhow::anyhow!(
                    "Failed to restore workspace from snapshot {} (provider={} meta_keys={:?}): {}",
                    snapshot_id,
                    record.provider,
                    keys,
                    error
                )
            })?;

        info!(
            snapshot_id = %snapshot_id,
            exec_path = %workspace.exec_path.display(),
            "Restored workspace from snapshot"
        );

        Ok(workspace.exec_path)
    }

    /// Mount a snapshot as read-only for inspection.
    ///
    /// # Arguments
    ///
    /// * `snapshot_id` - ID of the snapshot to mount
    ///
    /// # Returns
    ///
    /// Path to the read-only mount.
    pub async fn mount_readonly(&self, snapshot_id: &str) -> Result<PathBuf> {
        if !self.is_enabled() {
            anyhow::bail!("Snapshot mounting not available (snapshots disabled)");
        }

        let provider = self
            .provider
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Snapshot provider not initialized"))?;

        // Find the snapshot record
        let record = self
            .get_snapshot(snapshot_id)
            .await
            .ok_or_else(|| anyhow::anyhow!("Snapshot not found: {}", snapshot_id))?;

        // Create a SnapshotRef from the record, preserving the provider-specific metadata
        let snapshot_ref = SnapshotRef {
            id: record.id.clone(),
            label: Some(record.label.clone()),
            provider: parse_provider_kind(&record.provider).unwrap_or_else(|| provider.kind()),
            meta: record.meta.clone(),
        };

        let mount_path = provider
            .mount_readonly(&snapshot_ref)
            .map_err(|error| {
                let mut keys: Vec<&str> = snapshot_ref.meta.keys().map(|k| k.as_str()).collect();
                keys.sort_unstable();
                anyhow::anyhow!(
                    "Failed to mount snapshot read-only {} (provider={} meta_keys={:?}): {}",
                    snapshot_id,
                    record.provider,
                    keys,
                    error
                )
            })?;

        info!(
            snapshot_id = %snapshot_id,
            mount_path = %mount_path.display(),
            "Mounted snapshot read-only"
        );

        Ok(mount_path)
    }

    /// Clean up resources when done.
    pub async fn cleanup(&self) -> Result<()> {
        if let (Some(provider), Some(workspace)) = (&self.provider, &self.workspace) {
            provider.cleanup(&workspace.cleanup_token).with_context(|| {
                format!(
                    "Failed to cleanup snapshot workspace: {}",
                    workspace.cleanup_token
                )
            })?;
            info!("Snapshot manager cleanup complete");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_snapshot_config_disabled() {
        let config = SnapshotConfig::disabled();
        assert!(!config.enabled);
        assert!(matches!(config.provider, SnapshotProviderKind::Disable));
    }

    #[test]
    fn test_snapshot_config_new() {
        let config = SnapshotConfig::new(SnapshotProviderKind::Git, PathBuf::from("/workspace"));
        assert!(config.enabled);
        assert!(matches!(config.provider, SnapshotProviderKind::Git));
        assert_eq!(config.workspace_path, PathBuf::from("/workspace"));
    }

    #[test]
    fn test_snapshot_config_disabled_provider() {
        let config =
            SnapshotConfig::new(SnapshotProviderKind::Disable, PathBuf::from("/workspace"));
        assert!(!config.enabled);
    }

    #[tokio::test]
    async fn test_snapshot_manager_disabled() {
        let config = SnapshotConfig::disabled();
        let manager = SnapshotManager::new(config).unwrap();

        assert!(!manager.is_enabled());

        // Snapshot creation should return None when disabled
        let result = manager.create_snapshot("test", None).await.unwrap();
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn test_snapshot_record_serialization() {
        let record = SnapshotRecord {
            id: "snap-123".to_string(),
            label: "before-test".to_string(),
            provider: "Git".to_string(),
            meta: std::collections::HashMap::new(),
            timestamp_ms: 1234567890000,
            command: Some("echo hello".to_string()),
            sequence: 1,
            meta: std::collections::HashMap::new(),
        };

        let json = serde_json::to_string(&record).unwrap();
        assert!(json.contains("snap-123"));
        assert!(json.contains("before-test"));

        let parsed: SnapshotRecord = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.id, record.id);
        assert_eq!(parsed.label, record.label);
        assert_eq!(parsed.sequence, record.sequence);
    }
}
