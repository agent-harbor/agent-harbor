// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Container and network cleanup/garbage collection utilities.
//!
//! This module provides utilities for cleaning up stale containers and networks
//! to prevent resource accumulation across repeated test runs. Key features:
//!
//! - **Container Cleanup**: Remove containers by name prefix, age, or state
//! - **Network Cleanup**: Remove networks and prune unused networks
//! - **Bulk Operations**: Clean all harbor-prefixed resources in one call
//!
//! # Resource Naming Conventions
//!
//! The harness creates containers and networks with specific naming patterns:
//! - Containers: `ah-<uuid>` (e.g., `ah-550e8400-e29b-41d4-a716-446655440000`)
//! - Networks: `harbor0` or custom names from [`NetworkSpec`]
//!
//! # Example
//!
//! ```ignore
//! use ah_container_runtime::{Runtime, RuntimeKind, cleanup};
//!
//! let runtime = Runtime::new(RuntimeKind::Docker);
//!
//! // List containers matching a prefix
//! let containers = cleanup::list_containers(&runtime, "ah-", true)?;
//!
//! // Clean up stopped containers
//! let removed = cleanup::cleanup_stopped_containers(&runtime, "ah-")?;
//! println!("Removed {} stopped containers", removed.len());
//!
//! // Clean up containers older than 1 hour
//! use std::time::Duration;
//! let stale = cleanup::cleanup_stale_containers(&runtime, "ah-", Duration::from_secs(3600))?;
//!
//! // Clean up a specific network
//! cleanup::cleanup_network(&runtime, "harbor0", false)?;
//!
//! // Prune all unused networks
//! cleanup::prune_networks(&runtime)?;
//! ```

use crate::{ContainerState, Runtime, RuntimeKind, binary_for};
use ah_process_output::ReliableOutput;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::process::Command;
use std::time::{Duration, SystemTime};
use tracing::{debug, info, warn};

// ============================================================================
// Container Information Types
// ============================================================================

/// Information about a container for cleanup operations.
///
/// This struct provides the metadata needed to make cleanup decisions,
/// including the container's name, state, creation time, and associated network.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerListEntry {
    /// Container name or ID.
    pub name: String,
    /// Current state of the container.
    pub state: ContainerState,
    /// When the container was created (if available).
    pub created_at: Option<SystemTime>,
    /// Network the container is attached to (if any).
    pub network: Option<String>,
    /// Image used to create the container.
    pub image: Option<String>,
}

/// Result of a cleanup operation.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CleanupResult {
    /// Names of successfully removed containers.
    pub removed: Vec<String>,
    /// Names of containers that failed to be removed, with error messages.
    pub failed: Vec<(String, String)>,
    /// Names of containers that were skipped (e.g., still running when not forced).
    pub skipped: Vec<String>,
}

impl CleanupResult {
    /// Returns true if all operations succeeded (nothing failed).
    pub fn is_success(&self) -> bool {
        self.failed.is_empty()
    }

    /// Returns the total number of containers processed.
    pub fn total_processed(&self) -> usize {
        self.removed.len() + self.failed.len() + self.skipped.len()
    }
}

/// Result of a network cleanup operation.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NetworkCleanupResult {
    /// Names of successfully removed networks.
    pub removed: Vec<String>,
    /// Names of networks that failed to be removed, with error messages.
    pub failed: Vec<(String, String)>,
}

impl NetworkCleanupResult {
    /// Returns true if all operations succeeded.
    pub fn is_success(&self) -> bool {
        self.failed.is_empty()
    }
}

// ============================================================================
// Container Cleanup Functions
// ============================================================================

/// List containers matching a name prefix.
///
/// # Arguments
///
/// * `runtime` - The container runtime to query
/// * `prefix` - Name prefix to filter containers (e.g., "ah-")
/// * `include_stopped` - Whether to include stopped containers in the listing
///
/// # Returns
///
/// A vector of [`ContainerListEntry`] for matching containers.
///
/// # Errors
///
/// Returns an error if the runtime command fails.
pub fn list_containers(
    runtime: &Runtime,
    prefix: &str,
    include_stopped: bool,
) -> Result<Vec<ContainerListEntry>> {
    let kind = runtime.kind();
    let bin = binary_for(kind);

    ensure_available(kind)?;

    match kind {
        RuntimeKind::Incus => list_containers_incus(bin, prefix, include_stopped),
        RuntimeKind::Docker | RuntimeKind::Podman => {
            list_containers_docker(bin, prefix, include_stopped)
        }
    }
}

/// List containers by Incus.
fn list_containers_incus(
    bin: &str,
    prefix: &str,
    include_stopped: bool,
) -> Result<Vec<ContainerListEntry>> {
    // incus list --format json returns detailed container information
    let output = runtime_command(bin).args(["list", "--format", "json"]).reliable_output()?;

    if !output.status.success() {
        bail!(
            "{} list failed: {}",
            bin,
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let containers: Vec<serde_json::Value> = serde_json::from_str(&stdout)
        .with_context(|| format!("failed to parse {} list JSON output", bin))?;

    let mut entries = Vec::new();

    for container in containers {
        let name = container["name"].as_str().unwrap_or_default();

        // Skip containers that don't match the prefix
        if !name.starts_with(prefix) {
            continue;
        }

        let state = match container["state"]["status"].as_str() {
            Some("Running") => ContainerState::Running,
            Some("Stopped") => ContainerState::Stopped,
            _ => ContainerState::Unknown,
        };

        // Skip stopped containers if not requested
        if !include_stopped && matches!(state, ContainerState::Stopped) {
            continue;
        }

        // Parse creation time from Incus
        // Incus provides created_at in ISO 8601 format
        let created_at = container["created_at"].as_str().and_then(parse_iso8601_timestamp);

        // Extract network name from expanded devices
        let network = container["expanded_devices"].as_object().and_then(|devices| {
            devices.iter().find_map(|(_, device)| {
                if device["type"].as_str() == Some("nic") {
                    device["network"].as_str().map(|s| s.to_string())
                } else {
                    None
                }
            })
        });

        // Extract image name
        let image = container["config"]["image.description"].as_str().map(|s| s.to_string());

        entries.push(ContainerListEntry {
            name: name.to_string(),
            state,
            created_at,
            network,
            image,
        });
    }

    Ok(entries)
}

/// List containers via Docker/Podman.
fn list_containers_docker(
    bin: &str,
    prefix: &str,
    include_stopped: bool,
) -> Result<Vec<ContainerListEntry>> {
    // docker ps with custom format for easy parsing
    // Format: NAME|STATUS|CREATED|NETWORK|IMAGE
    let mut cmd = runtime_command(bin);
    cmd.args([
        "ps",
        "--format",
        "{{.Names}}|{{.Status}}|{{.CreatedAt}}|{{.Networks}}|{{.Image}}",
    ]);

    if include_stopped {
        cmd.arg("-a");
    }

    // Filter by name prefix using Docker's filtering
    cmd.args(["--filter", &format!("name={}", prefix)]);

    let output = cmd.reliable_output()?;

    if !output.status.success() {
        bail!(
            "{} ps failed: {}",
            bin,
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut entries = Vec::new();

    for line in stdout.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }

        let parts: Vec<&str> = line.split('|').collect();
        if parts.len() < 5 {
            continue;
        }

        let name = parts[0].to_string();

        // Double-check prefix match (Docker filter is a contains match)
        if !name.starts_with(prefix) {
            continue;
        }

        let state = if parts[1].starts_with("Up") {
            ContainerState::Running
        } else if parts[1].contains("Paused") {
            ContainerState::Paused
        } else {
            ContainerState::Stopped
        };

        // Parse Docker's CreatedAt format: "2024-01-15 10:30:45 -0800 PST"
        let created_at = parse_docker_timestamp(parts[2]);

        let network = if parts[3].is_empty() {
            None
        } else {
            Some(parts[3].split(',').next().unwrap_or("").to_string())
        };

        let image = if parts[4].is_empty() {
            None
        } else {
            Some(parts[4].to_string())
        };

        entries.push(ContainerListEntry {
            name,
            state,
            created_at,
            network,
            image,
        });
    }

    Ok(entries)
}

/// Clean up stale containers older than the specified maximum age.
///
/// This function removes containers that:
/// 1. Match the specified name prefix
/// 2. Were created more than `max_age` ago
/// 3. Are currently stopped (running containers are skipped unless forced)
///
/// # Arguments
///
/// * `runtime` - The container runtime to use
/// * `prefix` - Name prefix to filter containers (e.g., "ah-")
/// * `max_age` - Maximum age; containers older than this are removed
///
/// # Returns
///
/// A [`CleanupResult`] describing what was removed, failed, or skipped.
///
/// # Example
///
/// ```ignore
/// use std::time::Duration;
///
/// // Remove containers older than 2 hours
/// let result = cleanup_stale_containers(&runtime, "ah-", Duration::from_secs(7200))?;
/// println!("Removed {} stale containers", result.removed.len());
/// ```
pub fn cleanup_stale_containers(
    runtime: &Runtime,
    prefix: &str,
    max_age: Duration,
) -> Result<CleanupResult> {
    let containers = list_containers(runtime, prefix, true)?;
    let now = SystemTime::now();
    let cutoff = now - max_age;

    let mut result = CleanupResult::default();

    for container in containers {
        // Skip containers without creation time (we can't determine age)
        let Some(created_at) = container.created_at else {
            debug!(
                "Skipping container {} - no creation time available",
                container.name
            );
            result.skipped.push(container.name);
            continue;
        };

        // Skip containers that are not old enough
        if created_at > cutoff {
            debug!(
                "Skipping container {} - not old enough (created at {:?})",
                container.name, created_at
            );
            result.skipped.push(container.name);
            continue;
        }

        // Skip running containers (use force_remove_container for those)
        if container.state == ContainerState::Running {
            debug!(
                "Skipping running container {} - use force_remove for running containers",
                container.name
            );
            result.skipped.push(container.name);
            continue;
        }

        // Remove the container
        info!("Removing stale container: {}", container.name);
        match remove_container(runtime, &container.name, false) {
            Ok(()) => {
                result.removed.push(container.name);
            }
            Err(e) => {
                warn!("Failed to remove container {}: {}", container.name, e);
                result.failed.push((container.name, e.to_string()));
            }
        }
    }

    Ok(result)
}

/// Clean up all stopped containers matching a name prefix.
///
/// # Arguments
///
/// * `runtime` - The container runtime to use
/// * `prefix` - Name prefix to filter containers (e.g., "ah-")
///
/// # Returns
///
/// A [`CleanupResult`] describing what was removed, failed, or skipped.
pub fn cleanup_stopped_containers(runtime: &Runtime, prefix: &str) -> Result<CleanupResult> {
    let containers = list_containers(runtime, prefix, true)?;
    let mut result = CleanupResult::default();

    for container in containers {
        // Only remove stopped containers
        if container.state != ContainerState::Stopped {
            debug!(
                "Skipping non-stopped container: {} (state: {:?})",
                container.name, container.state
            );
            result.skipped.push(container.name);
            continue;
        }

        info!("Removing stopped container: {}", container.name);
        match remove_container(runtime, &container.name, false) {
            Ok(()) => {
                result.removed.push(container.name);
            }
            Err(e) => {
                warn!("Failed to remove container {}: {}", container.name, e);
                result.failed.push((container.name, e.to_string()));
            }
        }
    }

    Ok(result)
}

/// Force remove a container even if it is running.
///
/// This function will forcefully stop and remove the container.
/// Use with caution as it may interrupt running processes.
///
/// # Arguments
///
/// * `runtime` - The container runtime to use
/// * `name` - The name of the container to remove
///
/// # Returns
///
/// `Ok(())` if the container was removed, or an error if removal failed.
pub fn force_remove_container(runtime: &Runtime, name: &str) -> Result<()> {
    remove_container(runtime, name, true)
}

/// Internal function to remove a container.
fn remove_container(runtime: &Runtime, name: &str, force: bool) -> Result<()> {
    let kind = runtime.kind();
    let bin = binary_for(kind);

    ensure_available(kind)?;

    let status = match kind {
        RuntimeKind::Incus => {
            if force {
                runtime_command(bin).args(["delete", "-f", name]).status()?
            } else {
                runtime_command(bin).args(["delete", name]).status()?
            }
        }
        RuntimeKind::Docker | RuntimeKind::Podman => {
            if force {
                runtime_command(bin).args(["rm", "-f", name]).status()?
            } else {
                runtime_command(bin).args(["rm", name]).status()?
            }
        }
    };

    if !status.success() {
        bail!("failed to remove container {}", name);
    }

    Ok(())
}

// ============================================================================
// Network Cleanup Functions
// ============================================================================

/// Clean up a network by name.
///
/// # Arguments
///
/// * `runtime` - The container runtime to use
/// * `name` - Name of the network to remove
/// * `force` - If true, remove even if containers are attached (disconnecting them first)
///
/// # Returns
///
/// `Ok(())` if the network was removed, or an error if removal failed.
pub fn cleanup_network(runtime: &Runtime, name: &str, force: bool) -> Result<()> {
    let kind = runtime.kind();
    let bin = binary_for(kind);

    ensure_available(kind)?;

    // If force is requested, first disconnect any attached containers
    if force {
        let attached = list_network_containers(runtime, name)?;
        for container in attached {
            info!(
                "Force disconnecting container {} from network {}",
                container, name
            );
            disconnect_container_from_network(runtime, name, &container)?;
        }
    }

    // Now remove the network
    let status = match kind {
        RuntimeKind::Incus => runtime_command(bin).args(["network", "delete", name]).status()?,
        RuntimeKind::Docker | RuntimeKind::Podman => {
            runtime_command(bin).args(["network", "rm", name]).status()?
        }
    };

    if !status.success() {
        bail!("failed to remove network {}", name);
    }

    info!("Removed network: {}", name);
    Ok(())
}

/// List containers attached to a network.
///
/// # Arguments
///
/// * `runtime` - The container runtime to use
/// * `network_name` - Name of the network to query
///
/// # Returns
///
/// A vector of container names attached to the network.
pub fn list_network_containers(runtime: &Runtime, network_name: &str) -> Result<Vec<String>> {
    let kind = runtime.kind();
    let bin = binary_for(kind);

    ensure_available(kind)?;

    match kind {
        RuntimeKind::Incus => list_network_containers_incus(bin, network_name),
        RuntimeKind::Docker | RuntimeKind::Podman => {
            list_network_containers_docker(bin, network_name)
        }
    }
}

/// List containers attached to an Incus network.
fn list_network_containers_incus(bin: &str, network_name: &str) -> Result<Vec<String>> {
    // Query all containers and filter by network
    let output = runtime_command(bin).args(["list", "--format", "json"]).reliable_output()?;

    if !output.status.success() {
        bail!(
            "{} list failed: {}",
            bin,
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let containers: Vec<serde_json::Value> = serde_json::from_str(&stdout)?;

    let mut attached = Vec::new();

    for container in containers {
        let name = container["name"].as_str().unwrap_or_default();

        // Check if any network device uses this network
        if let Some(devices) = container["expanded_devices"].as_object() {
            for (_, device) in devices {
                if device["type"].as_str() == Some("nic")
                    && device["network"].as_str() == Some(network_name)
                {
                    attached.push(name.to_string());
                    break;
                }
            }
        }
    }

    Ok(attached)
}

/// List containers attached to a Docker/Podman network.
fn list_network_containers_docker(bin: &str, network_name: &str) -> Result<Vec<String>> {
    // docker network inspect returns containers in the Containers field
    let output = runtime_command(bin)
        .args([
            "network",
            "inspect",
            network_name,
            "--format",
            "{{json .Containers}}",
        ])
        .reliable_output()?;

    if !output.status.success() {
        // Network might not exist
        return Ok(Vec::new());
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let containers: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap_or_default();

    let mut attached = Vec::new();

    if let Some(obj) = containers.as_object() {
        for (_, container) in obj {
            if let Some(name) = container["Name"].as_str() {
                attached.push(name.to_string());
            }
        }
    }

    Ok(attached)
}

/// Disconnect a container from a network.
fn disconnect_container_from_network(
    runtime: &Runtime,
    network_name: &str,
    container_name: &str,
) -> Result<()> {
    let kind = runtime.kind();
    let bin = binary_for(kind);

    let status = match kind {
        RuntimeKind::Incus => {
            // For Incus, we need to remove the network device from the container
            // Find the device name first
            let output = runtime_command(bin)
                .args(["config", "device", "list", container_name])
                .reliable_output()?;

            if !output.status.success() {
                bail!("failed to list devices for container {}", container_name);
            }

            // For now, just stop the container to disconnect it
            // A more refined approach would remove only the specific network device
            runtime_command(bin).args(["stop", container_name]).status()?
        }
        RuntimeKind::Docker | RuntimeKind::Podman => runtime_command(bin)
            .args(["network", "disconnect", "-f", network_name, container_name])
            .status()?,
    };

    if !status.success() {
        bail!(
            "failed to disconnect container {} from network {}",
            container_name,
            network_name
        );
    }

    Ok(())
}

/// Prune unused networks.
///
/// This removes all networks that are not being used by any containers.
/// For Docker/Podman, this uses the built-in `network prune` command.
/// For Incus, it queries networks and removes those with no attached containers.
///
/// # Arguments
///
/// * `runtime` - The container runtime to use
///
/// # Returns
///
/// A [`NetworkCleanupResult`] describing what was removed.
pub fn prune_networks(runtime: &Runtime) -> Result<NetworkCleanupResult> {
    let kind = runtime.kind();
    let bin = binary_for(kind);

    ensure_available(kind)?;

    match kind {
        RuntimeKind::Docker | RuntimeKind::Podman => prune_networks_docker(bin),
        RuntimeKind::Incus => prune_networks_incus(bin),
    }
}

/// Prune unused Docker/Podman networks.
fn prune_networks_docker(bin: &str) -> Result<NetworkCleanupResult> {
    // docker network prune -f removes all unused networks
    let output = runtime_command(bin).args(["network", "prune", "-f"]).reliable_output()?;

    if !output.status.success() {
        bail!(
            "{} network prune failed: {}",
            bin,
            String::from_utf8_lossy(&output.stderr)
        );
    }

    // Parse the output to extract removed network names
    // Docker outputs: "Deleted Networks:\nnetwork1\nnetwork2\n"
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut result = NetworkCleanupResult::default();

    let mut in_deleted_section = false;
    for line in stdout.lines() {
        if line.contains("Deleted Networks:") {
            in_deleted_section = true;
            continue;
        }
        if in_deleted_section && !line.is_empty() {
            result.removed.push(line.trim().to_string());
        }
    }

    Ok(result)
}

/// Prune unused Incus networks.
fn prune_networks_incus(bin: &str) -> Result<NetworkCleanupResult> {
    // Incus doesn't have a built-in prune command, so we query networks
    // and remove those with no attached containers (excluding managed networks)

    let output = runtime_command(bin)
        .args(["network", "list", "--format", "json"])
        .reliable_output()?;

    if !output.status.success() {
        bail!(
            "{} network list failed: {}",
            bin,
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let networks: Vec<serde_json::Value> = serde_json::from_str(&stdout)?;

    let mut result = NetworkCleanupResult::default();

    for network in networks {
        let name = network["name"].as_str().unwrap_or_default();

        // Skip managed networks (like incusbr0) and default networks
        let managed = network["managed"].as_bool().unwrap_or(false);
        if managed && name.starts_with("incus") {
            continue;
        }

        // Check if any containers are using this network
        let used = network["used_by"].as_array().map(|arr| arr.len()).unwrap_or(0);

        if used == 0 {
            info!("Pruning unused network: {}", name);
            match runtime_command(bin).args(["network", "delete", name]).status() {
                Ok(status) if status.success() => {
                    result.removed.push(name.to_string());
                }
                Ok(_) => {
                    result.failed.push((name.to_string(), "delete command failed".to_string()));
                }
                Err(e) => {
                    result.failed.push((name.to_string(), e.to_string()));
                }
            }
        }
    }

    Ok(result)
}

/// List all networks with optional prefix filter.
///
/// # Arguments
///
/// * `runtime` - The container runtime to use
/// * `prefix` - Optional prefix to filter network names
///
/// # Returns
///
/// A vector of network names.
pub fn list_networks(runtime: &Runtime, prefix: Option<&str>) -> Result<Vec<String>> {
    let kind = runtime.kind();
    let bin = binary_for(kind);

    ensure_available(kind)?;

    let output = match kind {
        RuntimeKind::Incus => runtime_command(bin)
            .args(["network", "list", "--format", "csv"])
            .reliable_output()?,
        RuntimeKind::Docker | RuntimeKind::Podman => runtime_command(bin)
            .args(["network", "ls", "--format", "{{.Name}}"])
            .reliable_output()?,
    };

    if !output.status.success() {
        bail!(
            "{} network list failed: {}",
            bin,
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut networks = Vec::new();

    for line in stdout.lines() {
        let name = if matches!(kind, RuntimeKind::Incus) {
            // CSV format: NAME,TYPE,MANAGED,DESCRIPTION,...
            line.split(',').next().unwrap_or("")
        } else {
            line.trim()
        };

        if name.is_empty() {
            continue;
        }

        // Apply prefix filter if specified
        if let Some(p) = prefix {
            if !name.starts_with(p) {
                continue;
            }
        }

        networks.push(name.to_string());
    }

    Ok(networks)
}

// ============================================================================
// Bulk Cleanup Functions
// ============================================================================

/// Clean up all harbor-prefixed resources.
///
/// This function removes all containers and networks that were created by
/// the harbor test harness. It uses the standard naming prefixes:
/// - Containers: `ah-` prefix
/// - Networks: `harbor` prefix
///
/// # Arguments
///
/// * `runtime` - The container runtime to use
/// * `force` - If true, force remove running containers and networks with attached containers
///
/// # Returns
///
/// A tuple of (container_result, network_result) describing what was cleaned up.
pub fn cleanup_all_harbor_resources(
    runtime: &Runtime,
    force: bool,
) -> Result<(CleanupResult, NetworkCleanupResult)> {
    info!("Cleaning up all harbor resources...");

    // Clean up containers first
    let container_result = if force {
        cleanup_all_containers_force(runtime, "ah-")?
    } else {
        cleanup_stopped_containers(runtime, "ah-")?
    };

    info!(
        "Container cleanup: {} removed, {} failed, {} skipped",
        container_result.removed.len(),
        container_result.failed.len(),
        container_result.skipped.len()
    );

    // Clean up harbor networks
    let mut network_result = NetworkCleanupResult::default();
    let harbor_networks = list_networks(runtime, Some("harbor"))?;

    for network in harbor_networks {
        match cleanup_network(runtime, &network, force) {
            Ok(()) => {
                network_result.removed.push(network);
            }
            Err(e) => {
                warn!("Failed to remove network {}: {}", network, e);
                network_result.failed.push((network, e.to_string()));
            }
        }
    }

    info!(
        "Network cleanup: {} removed, {} failed",
        network_result.removed.len(),
        network_result.failed.len()
    );

    Ok((container_result, network_result))
}

/// Force clean up all containers matching a prefix (including running ones).
fn cleanup_all_containers_force(runtime: &Runtime, prefix: &str) -> Result<CleanupResult> {
    let containers = list_containers(runtime, prefix, true)?;
    let mut result = CleanupResult::default();

    for container in containers {
        info!(
            "Force removing container: {} (state: {:?})",
            container.name, container.state
        );
        match remove_container(runtime, &container.name, true) {
            Ok(()) => {
                result.removed.push(container.name);
            }
            Err(e) => {
                warn!("Failed to remove container {}: {}", container.name, e);
                result.failed.push((container.name, e.to_string()));
            }
        }
    }

    Ok(result)
}

// ============================================================================
// Helper Functions
// ============================================================================

/// Ensure the runtime binary is available.
///
/// Resolution goes through [`crate::runtime_binary_available`] — the single
/// portable `PATH` lookup — rather than a second, differently-worded copy of the
/// rule. This module previously carried its own `sh -c "command -v <bin>"`
/// probe, which reports every runtime absent on a host without a POSIX shell;
/// see [`crate::locate_program`] for why that is a silent false negative rather
/// than a harmless one.
pub(crate) fn ensure_available(kind: RuntimeKind) -> Result<()> {
    let bin = binary_for(kind);
    if !crate::runtime_binary_available(kind) {
        bail!("runtime {} is not available on this host", bin)
    }
    Ok(())
}

/// Parse an ISO 8601 timestamp string to SystemTime.
///
/// Handles formats like:
/// - `2024-01-15T10:30:45.123456789Z`
/// - `2024-01-15T10:30:45Z`
fn parse_iso8601_timestamp(s: &str) -> Option<SystemTime> {
    // Simple parsing - extract date/time parts
    // Format: YYYY-MM-DDTHH:MM:SS...
    let s = s.trim();
    if s.len() < 19 {
        return None;
    }

    let parts: Vec<&str> = s[..19].split(['T', '-', ':']).collect();
    if parts.len() < 6 {
        return None;
    }

    let year: i32 = parts[0].parse().ok()?;
    let month: u32 = parts[1].parse().ok()?;
    let day: u32 = parts[2].parse().ok()?;
    let hour: u32 = parts[3].parse().ok()?;
    let minute: u32 = parts[4].parse().ok()?;
    let second: u32 = parts[5].parse().ok()?;

    // Convert to Unix timestamp (simplified calculation)
    // This is a rough approximation - for production code, use chrono crate
    let days_since_epoch = days_since_unix_epoch(year, month, day)?;
    let seconds = days_since_epoch * 86400 + (hour * 3600 + minute * 60 + second) as i64;

    Some(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds as u64))
}

/// Calculate days since Unix epoch for a given date.
fn days_since_unix_epoch(year: i32, month: u32, day: u32) -> Option<i64> {
    // Days in each month (non-leap year)
    const DAYS_IN_MONTH: [u32; 12] = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];

    if !(1..=12).contains(&month) || day < 1 {
        return None;
    }

    // Count days from 1970-01-01
    let mut days: i64 = 0;

    // Add days for complete years
    for y in 1970..year {
        days += if is_leap_year(y) { 366 } else { 365 };
    }
    for y in (year..1970).rev() {
        days -= if is_leap_year(y) { 366 } else { 365 };
    }

    // Add days for complete months
    for m in 1..month {
        let mut d = DAYS_IN_MONTH[(m - 1) as usize] as i64;
        if m == 2 && is_leap_year(year) {
            d += 1;
        }
        days += d;
    }

    // Add remaining days
    days += (day - 1) as i64;

    Some(days)
}

/// Check if a year is a leap year.
fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

/// Parse Docker's timestamp format to SystemTime.
///
/// Docker uses format like: "2024-01-15 10:30:45 -0800 PST"
fn parse_docker_timestamp(s: &str) -> Option<SystemTime> {
    let s = s.trim();
    if s.len() < 19 {
        return None;
    }

    // Extract "2024-01-15 10:30:45" part
    let datetime_part = &s[..19];
    let parts: Vec<&str> = datetime_part.split(['-', ' ', ':']).collect();
    if parts.len() < 6 {
        return None;
    }

    let year: i32 = parts[0].parse().ok()?;
    let month: u32 = parts[1].parse().ok()?;
    let day: u32 = parts[2].parse().ok()?;
    let hour: u32 = parts[3].parse().ok()?;
    let minute: u32 = parts[4].parse().ok()?;
    let second: u32 = parts[5].parse().ok()?;

    let days_since_epoch = days_since_unix_epoch(year, month, day)?;
    let seconds = days_since_epoch * 86400 + (hour * 3600 + minute * 60 + second) as i64;

    Some(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds as u64))
}

// ============================================================================
// Unit Tests
// ============================================================================

/// A container runtime's CLI runs whatever plugins the host installed: it inherits
/// none of the server's secrets.
fn runtime_command(bin: &str) -> Command {
    let mut command = Command::new(bin);
    ah_proc_contain::server_secrets::scrub_std(&mut command);
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cleanup_cli_inherits_no_server_secret() {
        let command = runtime_command("docker");
        for name in ah_proc_contain::server_secrets::SERVER_SECRET_ENV_VARS {
            let key = std::ffi::OsStr::new(name);
            assert!(
                command.get_envs().any(|(k, v)| k == key && v.is_none()),
                "cleanup inherits {name}"
            );
        }
    }

    #[test]
    fn test_cleanup_result_is_success() {
        let mut result = CleanupResult::default();
        assert!(result.is_success());

        result.removed.push("container1".to_string());
        assert!(result.is_success());

        result.failed.push(("container2".to_string(), "error".to_string()));
        assert!(!result.is_success());
    }

    #[test]
    fn test_cleanup_result_total_processed() {
        let mut result = CleanupResult::default();
        assert_eq!(result.total_processed(), 0);

        result.removed.push("a".to_string());
        result.failed.push(("b".to_string(), "err".to_string()));
        result.skipped.push("c".to_string());
        assert_eq!(result.total_processed(), 3);
    }

    #[test]
    fn test_network_cleanup_result_is_success() {
        let mut result = NetworkCleanupResult::default();
        assert!(result.is_success());

        result.removed.push("net1".to_string());
        assert!(result.is_success());

        result.failed.push(("net2".to_string(), "error".to_string()));
        assert!(!result.is_success());
    }

    #[test]
    fn test_parse_iso8601_timestamp_basic() {
        let result = parse_iso8601_timestamp("2024-01-15T10:30:45.123456789Z");
        assert!(result.is_some());
    }

    #[test]
    fn test_parse_iso8601_timestamp_short() {
        let result = parse_iso8601_timestamp("2024-01-15T10:30:45Z");
        assert!(result.is_some());
    }

    #[test]
    fn test_parse_iso8601_timestamp_invalid() {
        let result = parse_iso8601_timestamp("not-a-timestamp");
        assert!(result.is_none());

        let result = parse_iso8601_timestamp("");
        assert!(result.is_none());
    }

    #[test]
    fn test_parse_docker_timestamp() {
        let result = parse_docker_timestamp("2024-01-15 10:30:45 -0800 PST");
        assert!(result.is_some());
    }

    #[test]
    fn test_parse_docker_timestamp_invalid() {
        let result = parse_docker_timestamp("invalid");
        assert!(result.is_none());
    }

    #[test]
    fn test_is_leap_year() {
        assert!(is_leap_year(2000)); // Divisible by 400
        assert!(is_leap_year(2024)); // Divisible by 4, not 100
        assert!(!is_leap_year(1900)); // Divisible by 100, not 400
        assert!(!is_leap_year(2023)); // Not divisible by 4
    }

    #[test]
    fn test_days_since_unix_epoch_known_values() {
        // 1970-01-01 should be 0
        assert_eq!(days_since_unix_epoch(1970, 1, 1), Some(0));

        // 1970-01-02 should be 1
        assert_eq!(days_since_unix_epoch(1970, 1, 2), Some(1));

        // 1971-01-01 should be 365
        assert_eq!(days_since_unix_epoch(1971, 1, 1), Some(365));
    }

    #[test]
    fn test_container_list_entry_serialization() {
        let entry = ContainerListEntry {
            name: "test-container".to_string(),
            state: ContainerState::Running,
            created_at: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1000)),
            network: Some("bridge".to_string()),
            image: Some("alpine:latest".to_string()),
        };

        let json = serde_json::to_string(&entry).expect("should serialize");
        assert!(json.contains("test-container"));
        assert!(json.contains("Running"));

        let deserialized: ContainerListEntry =
            serde_json::from_str(&json).expect("should deserialize");
        assert_eq!(deserialized.name, entry.name);
        assert_eq!(deserialized.state, entry.state);
    }

    #[test]
    fn test_binary_for() {
        assert_eq!(binary_for(RuntimeKind::Docker), "docker");
        assert_eq!(binary_for(RuntimeKind::Podman), "podman");
        assert_eq!(binary_for(RuntimeKind::Incus), "incus");
    }
}
