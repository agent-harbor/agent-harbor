// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Optional ZFS / Btrfs workspace pool setup step ("step 5b").
//!
//! This step asserts that the canonical snapshot-capable workspace pool
//! already exists on the remote host before the follower install step
//! starts laying out per-session state inside it. It is OFF by default
//! and gets wired into the standard plan only when `StepOptions::setup_zfs`
//! is true (see [`crate::plan::ProvisionPlan::standard_with_options`]).
//!
//! # Position in the standard plan
//!
//! ```text
//! 1. OsDetection
//! 2. NixInstall
//! 3. BuildPrerequisites
//! 4. SshKeySetup
//! 5. WorkspaceSetup
//! 5b. ZfsSetup        <-- this step (optional)
//! 6. FollowerInstall  (only in `::full`)
//! 7. FleetEnroll      (only in `::full`)
//! ```
//!
//! # Verification, not creation
//!
//! The actual pool / subvolume creation is part of the *image build* — see
//! the Packer templates in `/Users/zahary/metacraft/ah-vm-image-templates/`
//! (M21: `templates/ah-alpine-zfs-*.pkr.hcl`, `templates/ah-ubuntu-zfs-*.pkr.hcl`,
//! `scripts/setup-zfs-pool-linux.sh`). This step is a guard rail that
//! ensures the provisioned host actually carries the expected
//! snapshot-capable FS before downstream code starts relying on it
//! (M24 fenced_sync, M25 result archival, M27 leader/followers).
//!
//! # Per-OS support
//!
//! - **Linux**: ZFS (verified via `zpool list <name>` + `zfs get mountpoint`)
//!   or Btrfs (verified via `btrfs subvolume list <mountpoint>`).
//! - **macOS**: skipped — APFS snapshots are the canonical FsSnapshot
//!   provider; no ZFS pool expected.
//! - **Windows**: skipped — ReFS / Storage Spaces is M21+ scope and the
//!   FsSnapshot story there is "AgentFS overlay" rather than a pool.

use crate::config::{ZfsFilesystemKind, ZfsSetupConfig};
use crate::error::Result;
use crate::step::{ProvisionStep, StepPhase, StepProgressEvent, StepResult, StepStatus};
use ah_domain_types::OperatingSystem;
use ah_remote_exec::RemoteExecutor;
use async_trait::async_trait;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

/// Timeout for ZFS pool inspection commands (10 seconds).
const ZFS_TIMEOUT: Duration = Duration::from_secs(10);

/// Optional ZFS / Btrfs workspace pool setup step.
///
/// See module-level docs for placement and semantics.
pub struct ZfsSetupStep {
    /// Operating system of the target host (propagated by the plan).
    os: Arc<RwLock<Option<OperatingSystem>>>,
    /// Configuration for the expected pool / volume layout.
    cfg: ZfsSetupConfig,
}

impl ZfsSetupStep {
    /// Create a new ZFS setup step from a config.
    pub fn new(cfg: ZfsSetupConfig) -> Self {
        Self {
            os: Arc::new(RwLock::new(None)),
            cfg,
        }
    }

    /// Set the target operating system.
    pub async fn set_os(&self, os: OperatingSystem) {
        *self.os.write().await = Some(os);
    }

    /// Get the target operating system.
    pub async fn get_os(&self) -> Option<OperatingSystem> {
        *self.os.read().await
    }

    /// Get the configured pool name.
    pub fn pool_name(&self) -> &str {
        &self.cfg.pool_name
    }

    /// Get the configured filesystem kind.
    pub fn kind(&self) -> ZfsFilesystemKind {
        self.cfg.kind
    }

    /// Check whether the configured ZFS pool exists on the remote.
    async fn zfs_pool_exists(&self, executor: &dyn RemoteExecutor) -> Result<bool> {
        let cmd = format!("zpool list -H -o name {} 2>/dev/null", self.cfg.pool_name);
        let result = executor.exec(&cmd, ZFS_TIMEOUT).await;
        match result {
            Ok(out) if out.is_success() => {
                let trimmed = out.stdout.trim();
                Ok(trimmed == self.cfg.pool_name)
            }
            Ok(_) => Ok(false),
            Err(_) => Ok(false),
        }
    }

    /// Check whether the configured Btrfs subvolume exists.
    async fn btrfs_subvol_exists(&self, executor: &dyn RemoteExecutor) -> Result<bool> {
        // Best-effort precondition: the mount point must exist as a
        // directory AND `btrfs subvolume show` must succeed against it.
        let cmd = format!(
            "test -d {mount} && btrfs subvolume show {mount} >/dev/null 2>&1 && echo ok || true",
            mount = self.cfg.mountpoint
        );
        let result = executor.exec(&cmd, ZFS_TIMEOUT).await;
        match result {
            Ok(out) => Ok(out.stdout.contains("ok")),
            Err(_) => Ok(false),
        }
    }
}

#[async_trait]
impl ProvisionStep for ZfsSetupStep {
    fn name(&self) -> &str {
        "ZfsSetup"
    }

    fn description(&self) -> &str {
        "Verify snapshot-capable workspace filesystem (ZFS pool or Btrfs subvolume) is present"
    }

    async fn is_satisfied(&self, executor: &dyn RemoteExecutor) -> Result<bool> {
        let os = self.get_os().await.unwrap_or(OperatingSystem::Linux);
        if !matches!(os, OperatingSystem::Linux) {
            // macOS uses APFS snapshots, Windows uses AgentFS overlay; no
            // pool check applies. Treat as satisfied so the standard plan
            // skips this step cleanly.
            return Ok(true);
        }
        match self.cfg.kind {
            ZfsFilesystemKind::Zfs => self.zfs_pool_exists(executor).await,
            ZfsFilesystemKind::Btrfs => self.btrfs_subvol_exists(executor).await,
        }
    }

    async fn execute(&self, executor: &dyn RemoteExecutor) -> Result<StepResult> {
        let start = Instant::now();
        let step_name = self.name();

        StepProgressEvent::new(step_name, StepPhase::Starting).emit();

        let os = self.get_os().await.unwrap_or(OperatingSystem::Linux);

        // Non-Linux: treat as Unsupported and let the plan continue.
        if !matches!(os, OperatingSystem::Linux) {
            let msg = format!(
                "ZFS/Btrfs setup is Linux-only; target OS {:?} has its own FsSnapshot provider",
                os
            );
            StepProgressEvent::new(step_name, StepPhase::Completed)
                .with_message(&msg)
                .emit();
            return Ok(StepResult::unsupported(step_name, msg, start.elapsed()));
        }

        StepProgressEvent::new(step_name, StepPhase::CheckingPrecondition).emit();

        let satisfied = match self.cfg.kind {
            ZfsFilesystemKind::Zfs => self.zfs_pool_exists(executor).await?,
            ZfsFilesystemKind::Btrfs => self.btrfs_subvol_exists(executor).await?,
        };

        if satisfied {
            let msg = match self.cfg.kind {
                ZfsFilesystemKind::Zfs => format!(
                    "ZFS pool '{}' present on remote",
                    self.cfg.pool_name
                ),
                ZfsFilesystemKind::Btrfs => format!(
                    "Btrfs subvolume at '{}' present on remote",
                    self.cfg.mountpoint
                ),
            };
            StepProgressEvent::new(step_name, StepPhase::PreconditionSatisfied)
                .with_message(&msg)
                .emit();
            return Ok(StepResult::skipped(step_name, msg, start.elapsed()));
        }

        // Not present — the step is a *guard rail*, not a creator. The
        // expectation is that a ZFS-enabled golden image was used (M21).
        // Report a structured Failed result so the plan surfaces this
        // clearly to the caller; downstream consumers (M27 leader/followers)
        // can choose how to handle.
        let msg = match self.cfg.kind {
            ZfsFilesystemKind::Zfs => format!(
                "ZFS pool '{}' not found on remote — expected a ZFS-enabled golden image (see M21 ah-vm-image-templates)",
                self.cfg.pool_name
            ),
            ZfsFilesystemKind::Btrfs => format!(
                "Btrfs subvolume at '{}' not found on remote — expected a Btrfs-enabled golden image",
                self.cfg.mountpoint
            ),
        };
        StepProgressEvent::new(step_name, StepPhase::Failed)
            .with_message(&msg)
            .emit();
        Ok(StepResult::new(
            step_name,
            StepStatus::Failed,
            msg,
            start.elapsed(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_remote_exec::{MockRemoteExecutor, ScriptedResponse};

    #[tokio::test]
    async fn test_zfs_pool_present_returns_skipped() {
        let mut mock = MockRemoteExecutor::new("h", "u");
        mock.script_response(
            "zpool list -H -o name ah-workspaces 2>/dev/null",
            ScriptedResponse::success("ah-workspaces\n"),
        );
        let step = ZfsSetupStep::new(ZfsSetupConfig::default());
        step.set_os(OperatingSystem::Linux).await;

        assert!(step.is_satisfied(&mock).await.unwrap());
        let res = step.execute(&mock).await.unwrap();
        assert_eq!(res.status, StepStatus::Skipped);
        assert!(res.message.contains("ah-workspaces"));
    }

    #[tokio::test]
    async fn test_zfs_pool_missing_returns_failed() {
        let mut mock = MockRemoteExecutor::new("h", "u");
        mock.script_response(
            "zpool list -H -o name ah-workspaces 2>/dev/null",
            ScriptedResponse::success(""),
        );
        let step = ZfsSetupStep::new(ZfsSetupConfig::default());
        step.set_os(OperatingSystem::Linux).await;

        assert!(!step.is_satisfied(&mock).await.unwrap());
        let res = step.execute(&mock).await.unwrap();
        assert_eq!(res.status, StepStatus::Failed);
        assert!(res.message.contains("not found"));
    }

    #[tokio::test]
    async fn test_btrfs_subvolume_present_returns_skipped() {
        let mut mock = MockRemoteExecutor::new("h", "u");
        let cfg = ZfsSetupConfig {
            kind: ZfsFilesystemKind::Btrfs,
            pool_name: "ah-workspaces".to_string(),
            mountpoint: "/srv/ah".to_string(),
        };
        mock.script_response(
            "test -d /srv/ah && btrfs subvolume show /srv/ah >/dev/null 2>&1 && echo ok || true",
            ScriptedResponse::success("ok\n"),
        );
        let step = ZfsSetupStep::new(cfg);
        step.set_os(OperatingSystem::Linux).await;

        let res = step.execute(&mock).await.unwrap();
        assert_eq!(res.status, StepStatus::Skipped);
    }

    #[tokio::test]
    async fn test_zfs_step_skipped_on_non_linux() {
        let mock = MockRemoteExecutor::new("h", "u");
        let step = ZfsSetupStep::new(ZfsSetupConfig::default());
        step.set_os(OperatingSystem::Macos).await;

        // is_satisfied returns true so plan skips with PreconditionSatisfied.
        assert!(step.is_satisfied(&mock).await.unwrap());
        let res = step.execute(&mock).await.unwrap();
        assert_eq!(res.status, StepStatus::Unsupported);
        assert!(res.message.contains("Linux-only"));
    }

    #[test]
    fn test_zfs_step_accessors() {
        let step = ZfsSetupStep::new(ZfsSetupConfig::default());
        assert_eq!(step.pool_name(), "ah-workspaces");
        assert_eq!(step.kind(), ZfsFilesystemKind::Zfs);
        assert_eq!(step.name(), "ZfsSetup");
    }
}
