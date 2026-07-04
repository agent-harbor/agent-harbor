// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Container lifecycle management trait.
//!
//! Defines the abstract interface for managing container lifecycle operations
//! including start, stop, and CRIU-based checkpoint/restore (pause/resume).
//! This trait manages the container itself — starting points within the
//! container are managed by the container's internal REST access point.
//!
//! ## Design
//!
//! The [`ContainerLifecycle`] trait is async and object-safe, allowing
//! implementations for Docker, Podman, Incus, and future runtimes.
//! Each method is fallible (returns [`Result`]) since container operations
//! are inherently I/O-bound and may fail due to runtime errors, permission
//! issues, or resource exhaustion.

use anyhow::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

use crate::{
    ContainerId, ImageSpec, MountSpec, NetworkSpec, ResourceLimits, RuntimeKind, UidGidMap,
};

/// Configuration for creating a new container.
///
/// Combines all the parameters needed to launch a container: image to use,
/// filesystem mounts, network settings, environment variables, resource
/// limits, and optional user mapping.
///
/// This struct is a simplified, opinionated subset of the full
/// [`crate::SandboxProfilePlan`] focused on the parameters relevant to
/// container lifecycle management.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContainerConfig {
    /// Container image to use.
    pub image: ImageSpec,

    /// Optional command override to run as the container command.
    ///
    /// These argv elements are appended after the image reference in
    /// `docker run`/`podman run` arguments. Leave empty to use the image's
    /// default `CMD`. Values are passed as separate arguments and are not
    /// shell-joined by the host runtime wrapper.
    #[serde(default)]
    pub command: Vec<String>,

    /// Filesystem mounts (workspace, caches, secrets).
    pub mounts: Vec<MountSpec>,

    /// Network configuration.
    pub network: NetworkSpec,

    /// Environment variables to set inside the container.
    pub environment: HashMap<String, String>,

    /// Resource limits (CPU, memory, PIDs).
    pub limits: ResourceLimits,

    /// Optional user/group mapping inside the container.
    pub user: Option<UidGidMap>,

    /// Optional human-readable name for the container.
    /// If not set, a UUID-based name will be generated.
    pub name: Option<String>,

    /// The container runtime to use.
    pub runtime: RuntimeKind,
}

/// Status of a container.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ContainerStatus {
    /// Container is running and accepting commands.
    Running,
    /// Container is paused (checkpointed via CRIU or runtime pause).
    Paused,
    /// Container has stopped (exited or was killed).
    Stopped,
    /// Container status could not be determined.
    Unknown,
}

/// Result of a container health check, providing more detail than just
/// running/stopped.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthCheck {
    /// Current container status.
    pub status: ContainerStatus,
    /// Optional message with additional details (e.g. exit code, error reason).
    pub message: Option<String>,
}

/// Abstract interface for managing container lifecycle.
///
/// Implementations handle the mechanics of starting, stopping, pausing
/// (via CRIU checkpoint), and resuming (via CRIU restore) containers.
/// Each method operates on a single container identified by
/// [`ContainerId`].
///
/// ## Pause/Resume Semantics
///
/// The `pause()` and `resume()` methods use CRIU (Checkpoint/Restore In
/// Userspace) when available. This preserves the full process state
/// (memory, file descriptors, network connections) and is significantly
/// faster than stopping and restarting the container.
///
/// When CRIU is not available, implementations may fall back to the
/// runtime's native pause mechanism (e.g. `docker pause` which uses
/// cgroups freezer) or return an error.
///
/// See <https://criu.org/Main_Page> for details on CRIU capabilities.
///
/// ## Thread Safety
///
/// Implementations must be `Send + Sync` to support concurrent use
/// from async runtimes.
#[async_trait]
pub trait ContainerLifecycle: Send + Sync {
    /// Start a new container from the given configuration.
    ///
    /// Returns the container ID that can be used with other lifecycle methods.
    /// The container should be running and ready to accept exec commands
    /// after this method returns successfully.
    async fn start(&self, config: &ContainerConfig) -> Result<ContainerId>;

    /// Stop a running container.
    ///
    /// This sends a graceful shutdown signal (SIGTERM) followed by a
    /// forceful kill (SIGKILL) after a timeout. The container's filesystem
    /// state is preserved but process state is lost.
    ///
    /// Returns `Ok(())` if the container was stopped or was already stopped.
    async fn stop(&self, id: &ContainerId) -> Result<()>;

    /// Pause a running container via CRIU checkpoint.
    ///
    /// Freezes all processes in the container and saves their state to disk.
    /// The container can later be resumed with [`ContainerLifecycle::resume()`]
    /// to continue exactly where it left off.
    ///
    /// Returns an error if CRIU is not available or the checkpoint fails.
    async fn pause(&self, id: &ContainerId) -> Result<()>;

    /// Resume a paused container via CRIU restore.
    ///
    /// Restores the process state from a previous [`ContainerLifecycle::pause()`]
    /// checkpoint. All processes continue from where they were frozen.
    ///
    /// Returns an error if the container was not paused or restore fails.
    async fn resume(&self, id: &ContainerId) -> Result<()>;

    /// Check whether a container is currently running.
    ///
    /// Returns a [`HealthCheck`] with the container's current status
    /// and optional diagnostic information.
    async fn is_running(&self, id: &ContainerId) -> Result<HealthCheck>;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verify that the `ContainerLifecycle` trait compiles with required bounds
    /// and can be used as a trait object (`dyn ContainerLifecycle`).
    ///
    /// This is a compile-time check — if the trait definition is broken
    /// (e.g. missing `Send + Sync`, not object-safe), this test will fail
    /// to compile.
    #[test]
    fn test_container_lifecycle_trait_compiles() {
        // Verify the trait is object-safe by requiring a function that accepts
        // `dyn ContainerLifecycle`. This won't compile if the trait isn't
        // object-safe.
        fn _assert_object_safe(_: &dyn ContainerLifecycle) {}

        // Verify Send + Sync bounds propagate through the trait.
        fn _assert_send_sync<T: Send + Sync>() {}

        // This line would fail to compile if ContainerLifecycle doesn't
        // require Send + Sync on implementors.
        fn _assert_trait_bounds<T: ContainerLifecycle>() {
            _assert_send_sync::<T>();
        }

        // Verify ContainerConfig can be constructed with all fields.
        let _config = ContainerConfig {
            image: ImageSpec {
                name: "test".to_string(),
                reference: "latest".to_string(),
                build_context: None,
                import_path: None,
            },
            command: vec![],
            mounts: vec![],
            network: NetworkSpec {
                name: "test-net".to_string(),
                subnet_cidr: None,
                dns: vec![],
                allow_egress: false,
                published_ports: vec![],
            },
            environment: HashMap::new(),
            limits: ResourceLimits::default(),
            user: None,
            name: Some("test-container".to_string()),
            runtime: RuntimeKind::Docker,
        };

        // Verify ContainerStatus enum variant equality and distinctness.
        assert_eq!(ContainerStatus::Running, ContainerStatus::Running);
        assert_ne!(ContainerStatus::Running, ContainerStatus::Stopped);
        assert_ne!(ContainerStatus::Paused, ContainerStatus::Unknown);

        // Verify HealthCheck construction.
        let health = HealthCheck {
            status: ContainerStatus::Running,
            message: Some("Container is healthy".to_string()),
        };
        assert_eq!(health.status, ContainerStatus::Running);
    }
}
