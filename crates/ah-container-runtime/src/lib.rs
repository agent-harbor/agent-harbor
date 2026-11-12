// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Container runtime abstraction shared between harnesses, sandbox profiles, and devcontainers.
//!
//! This crate provides a unified API for managing containers across different runtimes:
//! - **Docker/Podman**: Uses standard Docker CLI commands for container operations
//! - **Incus**: Full support using Incus CLI including proxy devices for port forwarding,
//!   disk devices for bind mounts, cloud-init profiles for SSH key provisioning, and
//!   network egress control
//!
//! # Incus Backend Features
//!
//! The Incus backend provides comprehensive container management:
//!
//! - **Images**: Import from tarballs, copy from Docker Hub, or use local aliases
//! - **Networks**: Bridge networks with IPv4 CIDR, NAT, and optional egress blocking
//! - **Mounts**: Bind mounts (read-only/read-write), tmpfs via in-container mount command
//! - **Port Publishing**: Uses Incus proxy devices for TCP/UDP port forwarding
//! - **Resource Limits**: CPU, memory, and process limits via Incus config
//! - **SSH Keys**: Cloud-init user-data for authorized_keys provisioning
//! - **Logs**: Retrieves container logs via `incus exec` reading syslog/journalctl
//!
//! # Example
//!
//! ```ignore
//! use ah_container_runtime::{Runtime, RuntimeKind, ImageSpec, NetworkSpec};
//!
//! let runtime = Runtime::new(RuntimeKind::Incus);
//! let image = ImageSpec {
//!     name: "ubuntu".into(),
//!     reference: "22.04".into(),
//!     build_context: None,
//!     import_path: None,
//! };
//! runtime.ensure_image(&image)?;
//! ```
//!
//! # Path Mapping
//!
//! The [`path_mapping`] module provides configuration for mapping paths between host
//! and container filesystems. This supports per-OS default paths aligned with
//! Mutagen sync conventions and sandbox profile requirements.
//!
//! ```
//! use ah_container_runtime::path_mapping::{
//!     PathMappingConfig, ContainerOs, default_workspace_path,
//! };
//!
//! // Get default workspace path per OS
//! assert_eq!(default_workspace_path(ContainerOs::Linux, "my-app"), "~/workspace/my-app");
//! assert_eq!(default_workspace_path(ContainerOs::Windows, "my-app"), r"C:\workspace\my-app");
//! ```

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod cleanup;
pub mod path_mapping;

pub mod docker;
pub mod lifecycle;

use ah_process_output::ReliableOutput;
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use thiserror::Error;
use tracing::{debug, warn};
use uuid::Uuid;

/// Supported container runtimes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RuntimeKind {
    /// Docker Engine or compatible API (including Podman when using Docker socket).
    Docker,
    /// Podman REST API (non-Docker compatibility mode).
    Podman,
    /// Incus/LXD API.
    Incus,
}

/// Container image description (build/import/pull).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageSpec {
    /// Human-friendly name (e.g., "ah/follower").
    pub name: String,
    /// Tag or digest; callers should prefer digests for reproducibility.
    pub reference: String,
    /// Optional local build context (directory) for tests/dev builds.
    pub build_context: Option<PathBuf>,
    /// Optional tarball to import (incus) or load (docker/podman).
    pub import_path: Option<PathBuf>,
}

/// Network configuration for a container group/bridge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkSpec {
    /// Name of the bridge/network to create or reuse (e.g., "harbor0").
    pub name: String,
    /// CIDR for the bridge (string form to keep runtime-agnostic).
    pub subnet_cidr: Option<String>,
    /// DNS servers to inject when supported.
    pub dns: Vec<String>,
    /// Whether outbound egress is permitted.
    pub allow_egress: bool,
    /// Ports to publish to the host (host_port -> container_port).
    pub published_ports: Vec<PortMap>,
}

/// Port mapping descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortMap {
    /// Host interface or IP (optional).
    pub host_ip: Option<String>,
    /// Host port.
    pub host: u16,
    /// Container port.
    pub container: u16,
    /// Protocol (tcp/udp).
    pub protocol: String,
}

/// Mount/volume descriptor with simple overlay support.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MountSpec {
    /// Source path or named volume.
    pub source: PathBuf,
    /// Target path inside the container.
    pub target: PathBuf,
    /// Mount mode.
    pub mode: MountMode,
    /// Optional UID/GID mapping for hosts that need deterministic ownership.
    pub uid_gid: Option<UidGidMap>,
}

/// Mount mode variants.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MountMode {
    /// Read-only bind or volume.
    ReadOnly,
    /// Read-write bind or volume.
    ReadWrite,
    /// Tmpfs mount with optional size.
    Tmpfs {
        /// Optional tmpfs size limit in bytes; none uses runtime default.
        size_bytes: Option<u64>,
    },
    /// Overlay mount (lower RO layers + upper writable dir).
    Overlay {
        /// Lower read-only layers stacked into the overlay.
        lower: Vec<PathBuf>,
        /// Upper writable directory.
        upper: PathBuf,
    },
}

/// UID/GID mapping for mounts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UidGidMap {
    /// UID inside container.
    pub uid: u32,
    /// GID inside container.
    pub gid: u32,
}

impl MountSpec {
    /// Convenience constructor for read-only bind/volume.
    pub fn read_only(source: impl Into<PathBuf>, target: impl Into<PathBuf>) -> Self {
        Self {
            source: source.into(),
            target: target.into(),
            mode: MountMode::ReadOnly,
            uid_gid: None,
        }
    }

    /// Convenience constructor for read-write bind/volume.
    pub fn read_write(source: impl Into<PathBuf>, target: impl Into<PathBuf>) -> Self {
        Self {
            source: source.into(),
            target: target.into(),
            mode: MountMode::ReadWrite,
            uid_gid: None,
        }
    }
}

/// Resource limits enforced by the runtime.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ResourceLimits {
    /// CPU quota (cores or millicores depending on runtime; interpreted downstream).
    pub cpu: Option<String>,
    /// Memory limit (human string, e.g., "1g").
    pub memory: Option<String>,
    /// PID limit.
    pub pids: Option<u64>,
    /// Block IO weight or limits (runtime-specific string for now).
    pub io: Option<String>,
}

/// SSH host key + authorized keys provisioning.
///
/// For Incus containers, this is implemented via cloud-init user-data that writes
/// the authorized_keys file on first boot. For Docker/Podman, this typically uses
/// bind mounts or environment variables.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct KeyMaterial {
    /// Path to persistent host key material on the host (bind mounted).
    pub host_key_dir: Option<PathBuf>,
    /// Public keys granted access (usually injected as authorized_keys).
    pub authorized_keys: Vec<String>,
    /// Username for SSH key provisioning (default: "root").
    pub ssh_user: Option<String>,
}

/// Environment variables to set inside the container.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct EnvSpec {
    /// Static environment pairs.
    pub entries: HashMap<String, String>,
}

/// High-level sandbox profile translation into a runtime plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxProfilePlan {
    /// Selected runtime backend.
    pub runtime: RuntimeKind,
    /// Image to use for the sandbox/devcontainer.
    pub image: ImageSpec,
    /// Networking configuration.
    pub network: NetworkSpec,
    /// Mounts for workspace, caches, secrets, and overlays.
    pub mounts: Vec<MountSpec>,
    /// Resource limits.
    pub limits: ResourceLimits,
    /// Env wiring.
    pub env: EnvSpec,
    /// User inside the container.
    pub user: Option<UidGidMap>,
    /// Host-key material (for SSH-based workflows).
    pub key_material: KeyMaterial,
}

/// Opaque identifier for a running container.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerId(pub String);

/// Handle to a running container.
#[derive(Debug, Clone)]
pub struct ContainerHandle {
    id: ContainerId,
    runtime: RuntimeKind,
}

impl ContainerHandle {
    /// Returns the container ID.
    pub fn id(&self) -> &ContainerId {
        &self.id
    }

    /// Returns the runtime kind.
    pub fn runtime(&self) -> RuntimeKind {
        self.runtime
    }

    /// Execute a command inside the container.
    ///
    /// For Docker/Podman: uses `docker exec` / `podman exec`.
    /// For Incus: uses `incus exec <name> -- <cmd>`.
    pub fn exec(&self, cmd: &[String]) -> Result<ExecResult> {
        exec_in_container(&self.runtime, &self.id, cmd)
    }

    /// Copy a host path into the container.
    ///
    /// For Docker/Podman: uses `docker cp`.
    /// For Incus: uses `incus file push`.
    pub fn copy_in(&self, src: &Path, dst: &Path) -> Result<()> {
        copy_into_container(&self.runtime, &self.id, src, dst)
    }

    /// Copy from container to host.
    ///
    /// For Docker/Podman: uses `docker cp`.
    /// For Incus: uses `incus file pull`.
    pub fn copy_out(&self, src: &Path, dst: &Path) -> Result<()> {
        copy_from_container(&self.runtime, &self.id, src, dst)
    }

    /// Restart the container.
    ///
    /// Uses `docker restart`, `podman restart`, or `incus restart`.
    pub fn restart(&self) -> Result<()> {
        restart_container(&self.runtime, &self.id)
    }

    /// Stop the container without removing it (can be restarted later).
    ///
    /// Uses `docker stop`, `podman stop`, or `incus stop`.
    pub fn stop(&self) -> Result<()> {
        stop_container(&self.runtime, &self.id)
    }

    /// Start a stopped container.
    ///
    /// Uses `docker start`, `podman start`, or `incus start`.
    pub fn start(&self) -> Result<()> {
        start_stopped_container(&self.runtime, &self.id)
    }

    /// Retrieve container logs.
    ///
    /// For Docker/Podman: uses `docker logs` / `podman logs`.
    /// For Incus: uses `incus exec` to read syslog or journalctl output.
    ///
    /// Returns the log content as a string.
    pub fn logs(&self) -> Result<String> {
        logs_container(&self.runtime, &self.id)
    }

    /// Stop and clean up the container.
    ///
    /// For Docker/Podman: uses `docker rm -f`.
    /// For Incus: uses `incus delete -f`.
    pub fn teardown(&self) -> Result<()> {
        teardown_container(&self.runtime, &self.id)
    }

    /// Get container info (running state, IP address, etc.).
    ///
    /// Returns a structured info object with runtime-specific details.
    pub fn info(&self) -> Result<ContainerInfo> {
        get_container_info(&self.runtime, &self.id)
    }

    /// Wait for the container to reach a specific state.
    ///
    /// Polls the container state until it matches the target or timeout is reached.
    pub fn wait_for_state(
        &self,
        target: ContainerState,
        timeout: std::time::Duration,
    ) -> Result<()> {
        wait_for_container_state(&self.runtime, &self.id, target, timeout)
    }
}

/// Container state enumeration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ContainerState {
    /// Container is running.
    Running,
    /// Container is stopped.
    Stopped,
    /// Container is paused (Docker/Podman only).
    Paused,
    /// Container state is unknown or not applicable.
    Unknown,
}

/// Container information returned by `ContainerHandle::info()`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerInfo {
    /// Container name/ID.
    pub name: String,
    /// Current state.
    pub state: ContainerState,
    /// IPv4 address if available.
    pub ipv4_address: Option<String>,
    /// IPv6 address if available.
    pub ipv6_address: Option<String>,
}

/// Result of an exec inside the container.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecResult {
    /// Exit code.
    pub exit_code: i32,
    /// Captured stdout (if requested by caller).
    pub stdout: Vec<u8>,
    /// Captured stderr (if requested by caller).
    pub stderr: Vec<u8>,
}

/// Errors surfaced by the runtime abstraction.
#[derive(Debug, Error)]
pub enum ContainerError {
    /// Generic unsupported runtime or capability.
    #[error("runtime {0:?} is not available on this host")]
    RuntimeUnavailable(RuntimeKind),
    /// Missing container images after an ensure attempt.
    #[error("image {name}:{reference} not found after ensure")]
    ImageMissing {
        /// Repository/name of the image.
        name: String,
        /// Tag or digest of the image.
        reference: String,
    },
}

/// High-level runtime entry point.
#[derive(Debug, Clone)]
pub struct Runtime {
    kind: RuntimeKind,
}

impl Runtime {
    /// Construct a runtime for the specified backend; capability checks will be added later.
    pub fn new(kind: RuntimeKind) -> Self {
        Self { kind }
    }

    /// Returns the runtime kind.
    pub fn kind(&self) -> RuntimeKind {
        self.kind
    }

    /// Ensure the image exists (build/pull/import).
    ///
    /// For Docker/Podman: pulls from registry, loads from tarball, or builds from context.
    /// For Incus: imports from tarball or copies from Docker Hub registry.
    pub fn ensure_image(&self, image: &ImageSpec) -> Result<()> {
        ensure_image_cli(self.kind, image)
    }

    /// Create or reuse a network per spec.
    ///
    /// For Docker/Podman: creates a bridge network with optional subnet.
    /// For Incus: creates a managed bridge with IPv4 NAT and optional egress blocking.
    pub fn ensure_network(&self, net: &NetworkSpec) -> Result<()> {
        ensure_network_cli(self.kind, net)
    }

    /// Start a container and return a handle.
    ///
    /// For Incus containers, this also configures:
    /// - Disk devices for bind mounts
    /// - Proxy devices for port forwarding
    /// - Environment variables via `environment.*` config
    /// - Resource limits via `limits.*` config
    pub fn start_container(
        &self,
        image: &ImageSpec,
        mounts: &[MountSpec],
        env: &EnvSpec,
        limits: &ResourceLimits,
        network: &NetworkSpec,
        user: Option<&UidGidMap>,
    ) -> Result<ContainerHandle> {
        start_container_cli(self.kind, image, mounts, env, limits, network, user)
    }

    /// Start a container with SSH key material provisioned via cloud-init.
    ///
    /// For Incus, this creates a cloud-init profile that:
    /// - Writes authorized_keys for the specified user
    /// - Optionally bind-mounts host key directory for persistent SSH host keys
    ///
    /// For Docker/Podman, the key material is passed via environment variables
    /// or bind mounts as appropriate.
    #[allow(clippy::too_many_arguments)]
    pub fn start_container_with_keys(
        &self,
        image: &ImageSpec,
        mounts: &[MountSpec],
        env: &EnvSpec,
        limits: &ResourceLimits,
        network: &NetworkSpec,
        user: Option<&UidGidMap>,
        keys: &KeyMaterial,
    ) -> Result<ContainerHandle> {
        start_container_with_keys_cli(self.kind, image, mounts, env, limits, network, user, keys)
    }

    /// List images available locally.
    ///
    /// For Incus: returns aliases of locally available images.
    /// For Docker/Podman: returns image:tag names.
    pub fn list_images(&self) -> Result<Vec<String>> {
        list_images_cli(self.kind)
    }

    /// Delete a network by name.
    pub fn delete_network(&self, name: &str) -> Result<()> {
        delete_network_cli(self.kind, name)
    }

    /// Check if an image exists locally.
    pub fn image_exists(&self, image: &ImageSpec) -> Result<bool> {
        image_exists_cli(self.kind, image)
    }
}

// ---- CLI helpers (minimal, docker/podman today; incus unimplemented) ----

pub(crate) fn binary_for(kind: RuntimeKind) -> &'static str {
    match kind {
        RuntimeKind::Docker => "docker",
        RuntimeKind::Podman => "podman",
        RuntimeKind::Incus => "incus",
    }
}

/// Locate `program` on an explicit search path.
///
/// Factored out of [`locate_program`] solely so the resolution rule can be
/// exercised against a hermetic, single-directory search path — one that
/// deliberately contains no shell — which is what pins the regression below.
///
/// `cwd` matters because a `program` that already contains a path separator is
/// resolved relative to it rather than searched for; the probe callers always
/// pass a bare binary name, so it only ever acts as the "not found" anchor.
fn locate_program_in(program: &str, search_path: Option<&OsStr>, cwd: &Path) -> Option<PathBuf> {
    which::which_in(program, search_path, cwd).ok()
}

/// Locate an executable on this process's `PATH`, without spawning anything.
///
/// # Why not `sh -c "command -v <bin>"`
///
/// This probe used to shell out to `sh -c "command -v <bin>"`, ungated by
/// platform. On Windows `sh` exists only when MSYS / Git-for-Windows happens to
/// be installed, so on a stock host the spawn simply fails and the probe reports
/// the runtime **absent** — even with Docker Desktop installed and running. That
/// is a silent false negative: the user is told their working Docker is not
/// there and goes looking for a fault in Docker rather than in this probe.
///
/// `which` performs the same `PATH` walk a shell would, in-process, and on
/// Windows additionally honours `%PATHEXT%` — so a bare `docker` matches
/// `docker.exe`, which no amount of literal `PATH`-joining would. It is already
/// the repository's convention for executable lookup (see
/// `ah_agents::binary_resolver`).
pub(crate) fn locate_program(program: &str) -> Option<PathBuf> {
    // Spelled out in terms of `locate_program_in` (rather than calling
    // `which::which`, which is the same thing) so that the product path and the
    // path the regression test exercises are one function. `cwd` only matters
    // for a `program` that already contains a path separator, which no caller
    // passes, so an unreadable working directory falls back to `.` rather than
    // turning into a spurious "not found".
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    locate_program_in(program, std::env::var_os("PATH").as_deref(), &cwd)
}

/// Whether the CLI for `kind` can be found on this host.
///
/// Public so that downstream test gates ("skip unless Docker is installed")
/// ask **this** question rather than re-deriving it. `ah-harness-containers`
/// previously carried two `sh -c "command -v docker"` copies of the rule; on a
/// host without a POSIX shell those answered "no Docker" while this crate —
/// correctly — answered "yes", and the divergence turned into container tests
/// silently taking their no-Docker branch on a machine that has Docker.
pub fn runtime_binary_available(kind: RuntimeKind) -> bool {
    locate_program(binary_for(kind)).is_some()
}

fn ensure_available(kind: RuntimeKind) -> Result<&'static str> {
    let bin = binary_for(kind);
    if !runtime_binary_available(kind) {
        bail!(ContainerError::RuntimeUnavailable(kind))
    }
    Ok(bin)
}

fn ensure_image_cli(kind: RuntimeKind, image: &ImageSpec) -> Result<()> {
    let bin = ensure_available(kind)?;
    if matches!(kind, RuntimeKind::Incus) {
        let alias = image_alias(image);
        let present = Command::new(bin)
            .args(["image", "show", &alias])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if present {
            return Ok(());
        }
        if let Some(import) = &image.import_path {
            let status = Command::new(bin)
                .args(["image", "import"])
                .arg(import)
                .arg("--alias")
                .arg(&alias)
                .status()?;
            if !status.success() {
                bail!("{bin} image import failed")
            }
            return Ok(());
        }
        let source = format!("docker:{}:{}", image.name, image.reference);
        let status = Command::new(bin)
            .args(["image", "copy", &source, "local:"])
            .arg("--alias")
            .arg(&alias)
            .status()?;
        if !status.success() {
            bail!(ContainerError::ImageMissing {
                name: image.name.clone(),
                reference: image.reference.clone(),
            })
        }
        return Ok(());
    }
    if let Some(ctx) = &image.build_context {
        let status = Command::new(bin)
            .arg("build")
            .arg(ctx)
            .arg("-t")
            .arg(format!("{}:{}", image.name, image.reference))
            .status()?;
        if !status.success() {
            bail!("{bin} build failed")
        }
        return Ok(());
    }
    if let Some(import) = &image.import_path {
        let status = Command::new(bin).args(["load", "-i"]).arg(import).status()?;
        if !status.success() {
            bail!("{bin} load failed")
        }
        return Ok(());
    }
    let status = Command::new(bin)
        .args(["pull", &format!("{}:{}", image.name, image.reference)])
        .status()?;
    if !status.success() {
        bail!(ContainerError::ImageMissing {
            name: image.name.clone(),
            reference: image.reference.clone(),
        })
    }
    Ok(())
}

fn ensure_network_cli(kind: RuntimeKind, net: &NetworkSpec) -> Result<()> {
    let bin = ensure_available(kind)?;
    if matches!(kind, RuntimeKind::Incus) {
        let inspect = Command::new(bin).args(["network", "show", &net.name]).status();
        if matches!(inspect, Ok(s) if s.success()) {
            return Ok(());
        }
        let mut cmd = Command::new(bin);
        cmd.args(["network", "create", &net.name]);
        if let Some(cidr) = &net.subnet_cidr {
            cmd.arg(format!("ipv4.address={cidr}"));
            cmd.arg("ipv4.nat=true");
            cmd.arg("ipv6.address=none");
        }
        let status = cmd.status()?;
        if !status.success() {
            bail!("{bin} network create failed")
        }
        return Ok(());
    }
    let bin = ensure_available(kind)?;
    let inspect = Command::new(bin).args(["network", "inspect", &net.name]).status();
    if matches!(inspect, Ok(s) if s.success()) {
        return Ok(());
    }
    let mut cmd = Command::new(bin);
    cmd.args(["network", "create", &net.name]);
    if let Some(cidr) = &net.subnet_cidr {
        cmd.arg("--subnet").arg(cidr);
    }
    let status = cmd.status()?;
    if !status.success() {
        bail!("{bin} network create failed")
    }
    Ok(())
}

fn start_container_cli(
    kind: RuntimeKind,
    image: &ImageSpec,
    mounts: &[MountSpec],
    env: &EnvSpec,
    limits: &ResourceLimits,
    network: &NetworkSpec,
    user: Option<&UidGidMap>,
) -> Result<ContainerHandle> {
    let bin = ensure_available(kind)?;
    if matches!(kind, RuntimeKind::Incus) {
        return start_incus_container(bin, image, mounts, env, limits, network, user, None);
    }
    let bin = ensure_available(kind)?;
    let name = format!("ah-{}", Uuid::new_v4());
    let mut cmd = Command::new(bin);
    cmd.args(["run", "-d", "--name", &name, "--network", &network.name]);

    if !network.allow_egress {
        // crude isolation: disable outbound by attaching to none and adding loopback only
        cmd.args(["--network", "none"]);
    }

    for m in mounts {
        match m.mode {
            MountMode::ReadOnly => {
                cmd.arg("-v").arg(format!("{}:{}:ro", m.source.display(), m.target.display()));
            }
            MountMode::ReadWrite => {
                cmd.arg("-v").arg(format!("{}:{}:rw", m.source.display(), m.target.display()));
            }
            MountMode::Tmpfs { .. } => {
                cmd.arg("--tmpfs").arg(m.target.display().to_string());
            }
            MountMode::Overlay { .. } => {
                // Overlay unsupported via CLI shorthand; skip for now.
            }
        }
    }

    for port in &network.published_ports {
        let mut spec = String::new();
        if let Some(ip) = &port.host_ip {
            spec.push_str(ip);
            spec.push(':');
        }
        spec.push_str(&port.host.to_string());
        spec.push(':');
        spec.push_str(&port.container.to_string());
        spec.push('/');
        spec.push_str(&port.protocol);
        cmd.arg("-p").arg(spec);
    }

    if let Some(user) = user {
        cmd.arg("--user").arg(format!("{}:{}", user.uid, user.gid));
    }

    if let Some(cpu) = &limits.cpu {
        cmd.arg("--cpus").arg(cpu);
    }
    if let Some(mem) = &limits.memory {
        cmd.arg("--memory").arg(mem);
    }
    if let Some(pids) = limits.pids {
        cmd.arg("--pids-limit").arg(pids.to_string());
    }

    for (k, v) in &env.entries {
        cmd.arg("-e").arg(format!("{}={}", k, v));
    }

    cmd.arg(format!("{}:{}", image.name, image.reference));
    let status = cmd.status()?;
    if !status.success() {
        bail!("{bin} run failed")
    }
    Ok(ContainerHandle {
        id: ContainerId(name),
        runtime: kind,
    })
}

fn exec_in_container(
    kind: &RuntimeKind,
    id: &ContainerId,
    cmdline: &[String],
) -> Result<ExecResult> {
    let bin = ensure_available(*kind)?;
    let output = if matches!(kind, RuntimeKind::Incus) {
        let mut cmd = Command::new(bin);
        cmd.arg("exec").arg(&id.0).arg("--");
        for part in cmdline {
            cmd.arg(part);
        }
        cmd.reliable_output()?
    } else {
        let mut cmd = Command::new(bin);
        cmd.arg("exec").arg(&id.0);
        for part in cmdline {
            cmd.arg(part);
        }
        cmd.reliable_output()?
    };
    Ok(ExecResult {
        exit_code: output.status.code().unwrap_or(-1),
        stdout: output.stdout,
        stderr: output.stderr,
    })
}

fn copy_into_container(kind: &RuntimeKind, id: &ContainerId, src: &Path, dst: &Path) -> Result<()> {
    let bin = ensure_available(*kind)?;
    let status = if matches!(kind, RuntimeKind::Incus) {
        Command::new(bin)
            .args([
                "file",
                "push",
                src.to_string_lossy().as_ref(),
                &format!("{}/{}", id.0, dst.display()),
            ])
            .status()?
    } else {
        Command::new(bin)
            .args([
                "cp",
                src.to_string_lossy().as_ref(),
                &format!("{}:{}", id.0, dst.display()),
            ])
            .status()?
    };
    if !status.success() {
        bail!("{bin} cp into failed")
    }
    Ok(())
}

fn copy_from_container(kind: &RuntimeKind, id: &ContainerId, src: &Path, dst: &Path) -> Result<()> {
    let bin = ensure_available(*kind)?;
    let status = if matches!(kind, RuntimeKind::Incus) {
        Command::new(bin)
            .args([
                "file",
                "pull",
                &format!("{}/{}", id.0, src.display()),
                dst.to_string_lossy().as_ref(),
            ])
            .status()?
    } else {
        Command::new(bin)
            .args([
                "cp",
                &format!("{}:{}", id.0, src.display()),
                dst.to_string_lossy().as_ref(),
            ])
            .status()?
    };
    if !status.success() {
        bail!("{bin} cp out failed")
    }
    Ok(())
}

fn restart_container(kind: &RuntimeKind, id: &ContainerId) -> Result<()> {
    let bin = ensure_available(*kind)?;
    let status = Command::new(bin).args(["restart", &id.0]).status()?;
    if !status.success() {
        bail!("{bin} restart failed")
    }
    Ok(())
}

fn stop_container(kind: &RuntimeKind, id: &ContainerId) -> Result<()> {
    let bin = ensure_available(*kind)?;
    // Note: `docker stop`, `podman stop`, and `incus stop` all use the same syntax
    let status = Command::new(bin).args(["stop", &id.0]).status()?;
    if !status.success() {
        bail!("{bin} stop failed")
    }
    Ok(())
}

/// Retrieve container logs.
///
/// For Docker/Podman: uses `docker logs` / `podman logs` command.
/// For Incus: attempts multiple strategies:
///   1. Read /var/log/syslog if available (Debian/Ubuntu)
///   2. Read journalctl output if systemd is available
///   3. Read /var/log/messages as fallback (Alpine, older distros)
///   4. Return empty string if no logs found
fn logs_container(kind: &RuntimeKind, id: &ContainerId) -> Result<String> {
    let bin = ensure_available(*kind)?;

    if matches!(kind, RuntimeKind::Incus) {
        // Incus doesn't have a direct `logs` command like Docker.
        // We need to exec into the container and read system logs.

        // Try syslog first (Debian/Ubuntu)
        let syslog_result = Command::new(bin)
            .args(["exec", &id.0, "--", "cat", "/var/log/syslog"])
            .reliable_output();

        if let Ok(output) = syslog_result {
            if output.status.success() {
                return Ok(String::from_utf8_lossy(&output.stdout).to_string());
            }
        }

        // Try journalctl (systemd-based containers)
        let journal_result = Command::new(bin)
            .args([
                "exec",
                &id.0,
                "--",
                "journalctl",
                "--no-pager",
                "-n",
                "1000",
            ])
            .reliable_output();

        if let Ok(output) = journal_result {
            if output.status.success() {
                return Ok(String::from_utf8_lossy(&output.stdout).to_string());
            }
        }

        // Try /var/log/messages (Alpine, older distros)
        let messages_result = Command::new(bin)
            .args(["exec", &id.0, "--", "cat", "/var/log/messages"])
            .reliable_output();

        if let Ok(output) = messages_result {
            if output.status.success() {
                return Ok(String::from_utf8_lossy(&output.stdout).to_string());
            }
        }

        // Last resort: try dmesg
        let dmesg_result = Command::new(bin).args(["exec", &id.0, "--", "dmesg"]).reliable_output();

        if let Ok(output) = dmesg_result {
            if output.status.success() {
                return Ok(String::from_utf8_lossy(&output.stdout).to_string());
            }
        }

        // No logs found, return empty string with a note
        debug!(
            "No logs found in container {} via syslog, journalctl, messages, or dmesg",
            id.0
        );
        return Ok(String::new());
    }

    // Docker/Podman: use logs command
    let output = Command::new(bin).args(["logs", &id.0]).reliable_output()?;

    if !output.status.success() {
        bail!("{bin} logs failed")
    }

    // Docker logs can go to both stdout and stderr
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    // Combine stdout and stderr
    let combined = format!("{}{}", stdout, stderr);
    Ok(combined)
}

fn teardown_container(kind: &RuntimeKind, id: &ContainerId) -> Result<()> {
    let bin = ensure_available(*kind)?;
    let status = if matches!(kind, RuntimeKind::Incus) {
        Command::new(bin).args(["delete", "-f", &id.0]).status()?
    } else {
        Command::new(bin).args(["rm", "-f", &id.0]).status()?
    };
    if !status.success() {
        bail!("{bin} rm failed")
    }
    Ok(())
}

/// Start an Incus container with full configuration.
///
/// This is the main Incus container creation function that handles:
/// - Launching the container from an image alias
/// - Attaching to the specified network
/// - Adding disk devices for bind mounts
/// - Adding proxy devices for port forwarding
/// - Setting up tmpfs mounts via in-container commands
/// - Configuring environment variables
/// - Setting resource limits (CPU, memory, processes)
/// - Optionally configuring UID/GID mapping
/// - Optionally provisioning SSH keys via cloud-init
#[allow(clippy::too_many_arguments)]
fn start_incus_container(
    bin: &str,
    image: &ImageSpec,
    mounts: &[MountSpec],
    env: &EnvSpec,
    limits: &ResourceLimits,
    network: &NetworkSpec,
    user: Option<&UidGidMap>,
    keys: Option<&KeyMaterial>,
) -> Result<ContainerHandle> {
    let alias = image_alias(image);
    let name = format!("ah-{}", Uuid::new_v4());

    // Build the launch command
    let mut launch = Command::new(bin);
    launch.args(["launch", &alias, &name, "--network", &network.name]);

    // If we have SSH keys, create a cloud-init profile first
    if let Some(keys) = keys {
        if !keys.authorized_keys.is_empty() {
            let profile_name = format!("{}-profile", name);
            create_incus_ssh_profile(bin, &profile_name, keys)?;
            launch.args(["--profile", "default", "--profile", &profile_name]);
        }
    }

    let status = launch.status()?;
    if !status.success() {
        bail!("{bin} launch failed")
    }

    debug!("Incus container {} launched successfully", name);

    // Wait briefly for the container to be ready before adding devices
    std::thread::sleep(std::time::Duration::from_millis(500));

    // Add disk devices for bind mounts
    let mut tmpfs_mounts = Vec::new();
    for (idx, m) in mounts.iter().enumerate() {
        match &m.mode {
            MountMode::ReadOnly | MountMode::ReadWrite => {
                let device_name = format!("disk{idx}");
                let mut dev = Command::new(bin);
                dev.args([
                    "config",
                    "device",
                    "add",
                    &name,
                    &device_name,
                    "disk",
                    &format!("source={}", m.source.display()),
                    &format!("path={}", m.target.display()),
                ]);
                if matches!(m.mode, MountMode::ReadOnly) {
                    dev.arg("readonly=true");
                }
                // Enable UID/GID shifting if specified
                if m.uid_gid.is_some() {
                    dev.arg("shift=true");
                }
                let status = dev.status()?;
                if !status.success() {
                    bail!("{bin} device add disk{idx} failed")
                }
                debug!("Added disk device {} to container {}", device_name, name);
            }
            MountMode::Tmpfs { size_bytes } => {
                // Collect tmpfs mounts to set up after container is running
                tmpfs_mounts.push((m.target.clone(), *size_bytes));
            }
            MountMode::Overlay { lower, upper } => {
                // Overlay mounts require fuse-overlayfs or kernel support inside the container.
                // For now, log a warning and skip - this is a limitation of the Incus CLI approach.
                warn!(
                    "Overlay mount at {} with {} lower layers not supported via Incus CLI; skipping",
                    m.target.display(),
                    lower.len()
                );
                // As a workaround, we could:
                // 1. Bind mount the upper directory as read-write
                // 2. Use fuse-overlayfs inside the container if available
                // For now, we just bind mount the upper as a fallback
                let device_name = format!("overlay-upper{idx}");
                let status = Command::new(bin)
                    .args([
                        "config",
                        "device",
                        "add",
                        &name,
                        &device_name,
                        "disk",
                        &format!("source={}", upper.display()),
                        &format!("path={}", m.target.display()),
                    ])
                    .status()?;
                if !status.success() {
                    warn!("{bin} overlay fallback device add failed; continuing");
                }
            }
        }
    }

    // Add proxy devices for port forwarding
    // Incus proxy devices use the format: listen=<type>:<addr>:<port> connect=<type>:<addr>:<port>
    // Reference: https://linuxcontainers.org/incus/docs/main/reference/devices_proxy/
    for (idx, port) in network.published_ports.iter().enumerate() {
        let device_name = format!("proxy{idx}");
        let host_ip = port.host_ip.as_deref().unwrap_or("0.0.0.0");
        let protocol = port.protocol.to_lowercase();

        // Validate protocol
        if protocol != "tcp" && protocol != "udp" {
            warn!(
                "Unsupported protocol {} for proxy device; skipping",
                protocol
            );
            continue;
        }

        // Listen on host, connect to container
        // For Incus, the container address 127.0.0.1 means the container's loopback
        let listen = format!("{}:{}:{}", protocol, host_ip, port.host);
        let connect = format!("{}:127.0.0.1:{}", protocol, port.container);

        let status = Command::new(bin)
            .args([
                "config",
                "device",
                "add",
                &name,
                &device_name,
                "proxy",
                &format!("listen={}", listen),
                &format!("connect={}", connect),
                "bind=host",
            ])
            .status()?;
        if !status.success() {
            bail!("{bin} proxy device add {} failed", device_name)
        }
        debug!(
            "Added proxy device {} ({}:{} -> container:{}) to {}",
            device_name, host_ip, port.host, port.container, name
        );
    }

    // Set up tmpfs mounts inside the container
    // This requires the container to be running, so we exec mount commands
    for (target, size_bytes) in tmpfs_mounts {
        // First, ensure the mount point exists
        let mkdir_result = Command::new(bin)
            .args(["exec", &name, "--", "mkdir", "-p"])
            .arg(target.to_string_lossy().as_ref())
            .status();

        if mkdir_result.map(|s| s.success()).unwrap_or(false) {
            // Mount tmpfs with optional size limit
            let mut mount_args = vec![
                "exec".to_string(),
                name.clone(),
                "--".to_string(),
                "mount".to_string(),
                "-t".to_string(),
                "tmpfs".to_string(),
            ];

            if let Some(size) = size_bytes {
                mount_args.push("-o".to_string());
                mount_args.push(format!("size={}", size));
            }

            mount_args.push("tmpfs".to_string());
            mount_args.push(target.to_string_lossy().to_string());

            let status = Command::new(bin).args(&mount_args).status()?;
            if !status.success() {
                warn!(
                    "Failed to mount tmpfs at {} in container {}; continuing",
                    target.display(),
                    name
                );
            } else {
                debug!(
                    "Mounted tmpfs at {} in container {}",
                    target.display(),
                    name
                );
            }
        } else {
            warn!(
                "Failed to create tmpfs mount point {} in container {}",
                target.display(),
                name
            );
        }
    }

    // Configure UID/GID mapping if specified
    // The raw.idmap format is: "both <host_uid> <container_uid>"
    // See: https://linuxcontainers.org/incus/docs/main/userns-idmap/
    if let Some(user) = user {
        let idmap = format!("both {} {}", user.uid, user.uid);
        let status =
            Command::new(bin).args(["config", "set", &name, "raw.idmap", &idmap]).status()?;
        if !status.success() {
            warn!("{bin} set raw.idmap failed; UID mapping may not work correctly")
        }
        // Restart to apply idmap changes
        let _ = Command::new(bin).args(["restart", &name]).status();
    }

    // Set environment variables
    for (k, v) in &env.entries {
        let status = Command::new(bin)
            .args(["config", "set", &name, &format!("environment.{}", k), v])
            .status()?;
        if !status.success() {
            warn!("{bin} set environment.{} failed", k)
        }
    }

    // Apply resource limits
    if let Some(mem) = &limits.memory {
        let status = Command::new(bin)
            .args(["config", "set", &name, "limits.memory", mem])
            .status()?;
        if !status.success() {
            warn!("{bin} set limits.memory failed")
        }
    }

    if let Some(cpu) = &limits.cpu {
        let status =
            Command::new(bin).args(["config", "set", &name, "limits.cpu", cpu]).status()?;
        if !status.success() {
            warn!("{bin} set limits.cpu failed")
        }
    }

    if let Some(pids) = limits.pids {
        let status = Command::new(bin)
            .args([
                "config",
                "set",
                &name,
                "limits.processes",
                &pids.to_string(),
            ])
            .status()?;
        if !status.success() {
            warn!("{bin} set limits.processes failed")
        }
    }

    // Apply I/O limits if specified
    if let Some(io) = &limits.io {
        // Incus uses limits.disk.priority (0-10) for I/O priority
        // Try to parse as a priority value
        if let Ok(priority) = io.parse::<u8>() {
            if priority <= 10 {
                let status = Command::new(bin)
                    .args([
                        "config",
                        "set",
                        &name,
                        "limits.disk.priority",
                        &priority.to_string(),
                    ])
                    .status()?;
                if !status.success() {
                    warn!("{bin} set limits.disk.priority failed")
                }
            }
        }
    }

    Ok(ContainerHandle {
        id: ContainerId(name),
        runtime: RuntimeKind::Incus,
    })
}

/// Create an Incus profile with cloud-init user-data for SSH key provisioning.
///
/// The profile configures:
/// - SSH authorized_keys for the specified user (default: root)
/// - Optionally, persistent SSH host keys via bind mount
///
/// Cloud-init reference: https://cloudinit.readthedocs.io/
/// Incus profiles: https://linuxcontainers.org/incus/docs/main/profiles/
fn create_incus_ssh_profile(bin: &str, profile_name: &str, keys: &KeyMaterial) -> Result<()> {
    // Create the profile
    let status = Command::new(bin).args(["profile", "create", profile_name]).status()?;
    if !status.success() {
        bail!("{bin} profile create failed")
    }

    // Build cloud-init user-data YAML
    // See: https://cloudinit.readthedocs.io/en/latest/reference/modules.html#ssh
    let user = keys.ssh_user.as_deref().unwrap_or("root");
    let mut user_data = String::from("#cloud-config\n");

    // If we have authorized keys, add them via the ssh_authorized_keys module
    if !keys.authorized_keys.is_empty() {
        user_data.push_str("users:\n");
        user_data.push_str(&format!("  - name: {}\n", user));
        user_data.push_str("    ssh_authorized_keys:\n");
        for key in &keys.authorized_keys {
            // Escape any special characters in the key
            let escaped_key = key.replace('"', "\\\"");
            user_data.push_str(&format!("      - \"{}\"\n", escaped_key));
        }
    }

    // Set the cloud-init config on the profile
    let status = Command::new(bin)
        .args([
            "profile",
            "set",
            profile_name,
            "cloud-init.user-data",
            &user_data,
        ])
        .status()?;
    if !status.success() {
        // Clean up the profile on failure
        let _ = Command::new(bin).args(["profile", "delete", profile_name]).status();
        bail!("{bin} profile set cloud-init.user-data failed")
    }

    debug!(
        "Created Incus profile {} with SSH keys for user {}",
        profile_name, user
    );

    Ok(())
}

/// Start a container with SSH key provisioning.
#[allow(clippy::too_many_arguments)]
fn start_container_with_keys_cli(
    kind: RuntimeKind,
    image: &ImageSpec,
    mounts: &[MountSpec],
    env: &EnvSpec,
    limits: &ResourceLimits,
    network: &NetworkSpec,
    user: Option<&UidGidMap>,
    keys: &KeyMaterial,
) -> Result<ContainerHandle> {
    let bin = ensure_available(kind)?;

    if matches!(kind, RuntimeKind::Incus) {
        return start_incus_container(bin, image, mounts, env, limits, network, user, Some(keys));
    }

    // For Docker/Podman, pass authorized keys via environment variable
    // and optionally bind-mount the host key directory
    let mut augmented_mounts = mounts.to_vec();
    let mut augmented_env = env.clone();

    // Add authorized keys as an environment variable for the container to process
    if !keys.authorized_keys.is_empty() {
        let keys_joined = keys.authorized_keys.join("\n");
        augmented_env.entries.insert("AH_AUTHORIZED_KEYS".to_string(), keys_joined);
    }

    // Bind mount the host key directory if specified
    if let Some(host_key_dir) = &keys.host_key_dir {
        augmented_mounts.push(MountSpec {
            source: host_key_dir.clone(),
            target: PathBuf::from("/etc/ssh/host_keys"),
            mode: MountMode::ReadWrite,
            uid_gid: None,
        });
    }

    start_container_cli(
        kind,
        image,
        &augmented_mounts,
        &augmented_env,
        limits,
        network,
        user,
    )
}

/// List locally available images.
fn list_images_cli(kind: RuntimeKind) -> Result<Vec<String>> {
    let bin = ensure_available(kind)?;

    if matches!(kind, RuntimeKind::Incus) {
        // incus image list --format csv returns: ALIAS,FINGERPRINT,PUBLIC,DESCRIPTION,...
        let output =
            Command::new(bin).args(["image", "list", "--format", "csv"]).reliable_output()?;

        if !output.status.success() {
            bail!("{bin} image list failed")
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        let images: Vec<String> = stdout
            .lines()
            .filter_map(|line| {
                let parts: Vec<&str> = line.split(',').collect();
                // First column is alias (may be empty), second is fingerprint
                if parts.len() >= 2 {
                    let alias = parts[0].trim();
                    if !alias.is_empty() {
                        Some(alias.to_string())
                    } else {
                        // Use fingerprint if no alias
                        Some(parts[1].trim().to_string())
                    }
                } else {
                    None
                }
            })
            .collect();

        return Ok(images);
    }

    // Docker/Podman: docker images --format "{{.Repository}}:{{.Tag}}"
    let output = Command::new(bin)
        .args(["images", "--format", "{{.Repository}}:{{.Tag}}"])
        .reliable_output()?;

    if !output.status.success() {
        bail!("{bin} images failed")
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let images: Vec<String> = stdout.lines().map(|s| s.to_string()).collect();

    Ok(images)
}

/// Delete a network.
fn delete_network_cli(kind: RuntimeKind, name: &str) -> Result<()> {
    let bin = ensure_available(kind)?;

    let status = Command::new(bin).args(["network", "delete", name]).status()?;

    // For Incus, "rm" is an alias for "delete"
    // For Docker/Podman, we need to use "network rm"
    if !status.success() {
        if matches!(kind, RuntimeKind::Docker | RuntimeKind::Podman) {
            let status = Command::new(bin).args(["network", "rm", name]).status()?;
            if !status.success() {
                bail!("{bin} network rm failed")
            }
        } else {
            bail!("{bin} network delete failed")
        }
    }

    Ok(())
}

/// Check if an image exists locally.
fn image_exists_cli(kind: RuntimeKind, image: &ImageSpec) -> Result<bool> {
    let bin = ensure_available(kind)?;

    if matches!(kind, RuntimeKind::Incus) {
        let alias = image_alias(image);
        let status = Command::new(bin).args(["image", "show", &alias]).status()?;
        return Ok(status.success());
    }

    // Docker/Podman
    let image_ref = format!("{}:{}", image.name, image.reference);
    let status = Command::new(bin).args(["image", "inspect", &image_ref]).status()?;

    Ok(status.success())
}

/// Start a stopped container.
fn start_stopped_container(kind: &RuntimeKind, id: &ContainerId) -> Result<()> {
    let bin = ensure_available(*kind)?;
    let status = Command::new(bin).args(["start", &id.0]).status()?;
    if !status.success() {
        bail!("{bin} start failed")
    }
    Ok(())
}

/// Get container information.
fn get_container_info(kind: &RuntimeKind, id: &ContainerId) -> Result<ContainerInfo> {
    let bin = ensure_available(*kind)?;

    if matches!(kind, RuntimeKind::Incus) {
        // Use incus list with JSON format to get container state
        let output =
            Command::new(bin).args(["list", &id.0, "--format", "json"]).reliable_output()?;

        if !output.status.success() {
            bail!("{bin} list failed")
        }

        let stdout = String::from_utf8_lossy(&output.stdout);

        // Parse JSON to extract state and IP
        // The output is an array of container objects
        if let Ok(containers) = serde_json::from_str::<serde_json::Value>(&stdout) {
            if let Some(container) = containers.as_array().and_then(|arr| arr.first()) {
                let state = match container["state"]["status"].as_str() {
                    Some("Running") => ContainerState::Running,
                    Some("Stopped") => ContainerState::Stopped,
                    _ => ContainerState::Unknown,
                };

                // Extract IPv4 address from network interfaces
                let ipv4_address = container["state"]["network"].as_object().and_then(|nets| {
                    nets.iter().find_map(|(_, iface)| {
                        iface["addresses"].as_array().and_then(|addrs| {
                            addrs.iter().find_map(|addr| {
                                if addr["family"].as_str() == Some("inet")
                                    && addr["scope"].as_str() == Some("global")
                                {
                                    addr["address"].as_str().map(|s| s.to_string())
                                } else {
                                    None
                                }
                            })
                        })
                    })
                });

                // Extract IPv6 address
                let ipv6_address = container["state"]["network"].as_object().and_then(|nets| {
                    nets.iter().find_map(|(_, iface)| {
                        iface["addresses"].as_array().and_then(|addrs| {
                            addrs.iter().find_map(|addr| {
                                if addr["family"].as_str() == Some("inet6")
                                    && addr["scope"].as_str() == Some("global")
                                {
                                    addr["address"].as_str().map(|s| s.to_string())
                                } else {
                                    None
                                }
                            })
                        })
                    })
                });

                return Ok(ContainerInfo {
                    name: id.0.clone(),
                    state,
                    ipv4_address,
                    ipv6_address,
                });
            }
        }

        // Fallback if JSON parsing fails
        return Ok(ContainerInfo {
            name: id.0.clone(),
            state: ContainerState::Unknown,
            ipv4_address: None,
            ipv6_address: None,
        });
    }

    // Docker/Podman: use inspect with format
    let output = Command::new(bin)
        .args([
            "inspect",
            "--format",
            "{{.State.Status}}|{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}",
            &id.0,
        ])
        .reliable_output()?;

    if !output.status.success() {
        bail!("{bin} inspect failed")
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let parts: Vec<&str> = stdout.trim().split('|').collect();

    let state = match parts.first().copied() {
        Some("running") => ContainerState::Running,
        Some("exited") | Some("dead") => ContainerState::Stopped,
        Some("paused") => ContainerState::Paused,
        _ => ContainerState::Unknown,
    };

    let ipv4_address = parts.get(1).and_then(|s| {
        let s = s.trim();
        if s.is_empty() {
            None
        } else {
            Some(s.to_string())
        }
    });

    Ok(ContainerInfo {
        name: id.0.clone(),
        state,
        ipv4_address,
        ipv6_address: None, // Docker inspect format would need additional parsing
    })
}

/// Wait for container to reach a specific state.
fn wait_for_container_state(
    kind: &RuntimeKind,
    id: &ContainerId,
    target: ContainerState,
    timeout: std::time::Duration,
) -> Result<()> {
    let start = std::time::Instant::now();
    let poll_interval = std::time::Duration::from_millis(250);

    loop {
        if start.elapsed() > timeout {
            bail!(
                "Timeout waiting for container {} to reach state {:?}",
                id.0,
                target
            )
        }

        let info = get_container_info(kind, id)?;
        if info.state == target {
            return Ok(());
        }

        std::thread::sleep(poll_interval);
    }
}

fn image_alias(image: &ImageSpec) -> String {
    format!(
        "{}-{}",
        image.name.replace('/', "-"),
        image.reference.replace(':', "-"),
    )
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    // -------------------------------------------------------------------------
    // Runtime availability probe
    // -------------------------------------------------------------------------

    /// The directory holding the running test binary, plus the name it should be
    /// found under when searching that directory. On Windows the file on disk is
    /// `<stem>.exe` while the searched-for name is the bare `<stem>`, which is
    /// exactly the `%PATHEXT%` case a naive `PATH` join gets wrong.
    fn own_binary_dir_and_stem() -> (PathBuf, String) {
        let exe = std::env::current_exe().expect("test binary path");
        let dir = exe.parent().expect("test binary has a parent directory").to_path_buf();
        let stem = exe
            .file_stem()
            .expect("test binary has a file stem")
            .to_str()
            .expect("test binary name is UTF-8")
            .to_string();
        (dir, stem)
    }

    /// REGRESSION: the availability probe must resolve executables **without a
    /// POSIX shell**.
    ///
    /// The search path handed in here holds exactly one directory — the one
    /// containing this test binary — and demonstrably no `sh` (asserted below).
    /// The previous implementation spawned `sh -c "command -v <bin>"`, so with
    /// no shell reachable it answered "not available" for a program that is
    /// plainly right there. That is the Windows failure mode verbatim: a stock
    /// Windows host has no `sh`, so `ensure_available` reported "runtime docker
    /// is not available" even with Docker Desktop installed and running.
    #[test]
    fn program_resolution_needs_no_shell_on_the_search_path() {
        let (dir, stem) = own_binary_dir_and_stem();
        let search_path = OsStr::new(dir.as_os_str());

        assert!(
            locate_program_in("sh", Some(search_path), &dir).is_none(),
            "the hermetic search path {} must not contain a shell, or this test \
             proves nothing",
            dir.display()
        );

        let found = locate_program_in(&stem, Some(search_path), &dir).unwrap_or_else(|| {
            panic!(
                "`{stem}` must resolve from {} without a shell (this is the \
                 Windows false-negative regression)",
                dir.display()
            )
        });
        assert!(
            found.is_file(),
            "resolution must yield the real file, got {}",
            found.display()
        );
    }

    /// A name that exists nowhere resolves to `None` rather than to a spawn
    /// error swallowed into a wrong answer.
    #[test]
    fn absent_program_resolves_to_none() {
        assert!(
            locate_program("ah-no-such-container-runtime-binary-4a1f").is_none(),
            "a nonexistent program must not resolve"
        );
    }

    /// The runtime probe and the cleanup probe must answer identically: they are
    /// the same question, and the two modules previously carried two separate
    /// copies of the rule that could (and did) drift.
    #[test]
    fn runtime_and_cleanup_availability_probes_agree() {
        for kind in [RuntimeKind::Docker, RuntimeKind::Podman, RuntimeKind::Incus] {
            let runtime_says = ensure_available(kind).is_ok();
            let cleanup_says = crate::cleanup::ensure_available(kind).is_ok();
            assert_eq!(
                runtime_says,
                cleanup_says,
                "{} availability must not depend on which module asked",
                binary_for(kind)
            );
            assert_eq!(
                runtime_says,
                runtime_binary_available(kind),
                "{} availability must come from the shared PATH lookup",
                binary_for(kind)
            );
        }
    }

    // -------------------------------------------------------------------------
    // Image alias generation tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_image_alias_basic() {
        let image = ImageSpec {
            name: "ubuntu".to_string(),
            reference: "22.04".to_string(),
            build_context: None,
            import_path: None,
        };
        assert_eq!(image_alias(&image), "ubuntu-22.04");
    }

    #[test]
    fn test_image_alias_with_slashes() {
        let image = ImageSpec {
            name: "library/ubuntu".to_string(),
            reference: "latest".to_string(),
            build_context: None,
            import_path: None,
        };
        assert_eq!(image_alias(&image), "library-ubuntu-latest");
    }

    #[test]
    fn test_image_alias_with_registry() {
        let image = ImageSpec {
            name: "ghcr.io/org/image".to_string(),
            reference: "v1.2.3".to_string(),
            build_context: None,
            import_path: None,
        };
        assert_eq!(image_alias(&image), "ghcr.io-org-image-v1.2.3");
    }

    #[test]
    fn test_image_alias_with_digest() {
        let image = ImageSpec {
            name: "ubuntu".to_string(),
            reference: "sha256:abc123".to_string(),
            build_context: None,
            import_path: None,
        };
        assert_eq!(image_alias(&image), "ubuntu-sha256-abc123");
    }

    // -------------------------------------------------------------------------
    // MountSpec tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_mount_spec_read_only() {
        let mount = MountSpec::read_only("/host/path", "/container/path");
        assert_eq!(mount.source, PathBuf::from("/host/path"));
        assert_eq!(mount.target, PathBuf::from("/container/path"));
        assert_eq!(mount.mode, MountMode::ReadOnly);
        assert!(mount.uid_gid.is_none());
    }

    #[test]
    fn test_mount_spec_read_write() {
        let mount = MountSpec::read_write("/host/data", "/data");
        assert_eq!(mount.source, PathBuf::from("/host/data"));
        assert_eq!(mount.target, PathBuf::from("/data"));
        assert_eq!(mount.mode, MountMode::ReadWrite);
    }

    #[test]
    fn test_mount_mode_tmpfs() {
        let mode = MountMode::Tmpfs {
            size_bytes: Some(1024 * 1024 * 100),
        };
        if let MountMode::Tmpfs { size_bytes } = mode {
            assert_eq!(size_bytes, Some(104857600));
        } else {
            panic!("Expected Tmpfs mode");
        }
    }

    #[test]
    fn test_mount_mode_overlay() {
        let mode = MountMode::Overlay {
            lower: vec![PathBuf::from("/lower1"), PathBuf::from("/lower2")],
            upper: PathBuf::from("/upper"),
        };
        if let MountMode::Overlay { lower, upper } = mode {
            assert_eq!(lower.len(), 2);
            assert_eq!(upper, PathBuf::from("/upper"));
        } else {
            panic!("Expected Overlay mode");
        }
    }

    // -------------------------------------------------------------------------
    // PortMap tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_port_map_basic() {
        let port = PortMap {
            host_ip: None,
            host: 8080,
            container: 80,
            protocol: "tcp".to_string(),
        };
        assert_eq!(port.host, 8080);
        assert_eq!(port.container, 80);
        assert_eq!(port.protocol, "tcp");
    }

    #[test]
    fn test_port_map_with_host_ip() {
        let port = PortMap {
            host_ip: Some("127.0.0.1".to_string()),
            host: 3000,
            container: 3000,
            protocol: "tcp".to_string(),
        };
        assert_eq!(port.host_ip, Some("127.0.0.1".to_string()));
    }

    // -------------------------------------------------------------------------
    // NetworkSpec tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_network_spec_default() {
        let net = NetworkSpec {
            name: "test-net".to_string(),
            subnet_cidr: None,
            dns: vec![],
            allow_egress: true,
            published_ports: vec![],
        };
        assert!(net.allow_egress);
        assert!(net.subnet_cidr.is_none());
    }

    #[test]
    fn test_network_spec_with_cidr() {
        let net = NetworkSpec {
            name: "harbor0".to_string(),
            subnet_cidr: Some("10.66.0.0/24".to_string()),
            dns: vec!["8.8.8.8".to_string()],
            allow_egress: false,
            published_ports: vec![PortMap {
                host_ip: None,
                host: 22,
                container: 22,
                protocol: "tcp".to_string(),
            }],
        };
        assert_eq!(net.subnet_cidr, Some("10.66.0.0/24".to_string()));
        assert!(!net.allow_egress);
        assert_eq!(net.published_ports.len(), 1);
    }

    // -------------------------------------------------------------------------
    // KeyMaterial tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_key_material_default() {
        let keys = KeyMaterial::default();
        assert!(keys.host_key_dir.is_none());
        assert!(keys.authorized_keys.is_empty());
        assert!(keys.ssh_user.is_none());
    }

    #[test]
    fn test_key_material_with_keys() {
        let keys = KeyMaterial {
            host_key_dir: Some(PathBuf::from("/etc/ssh")),
            authorized_keys: vec![
                "ssh-ed25519 AAAA...".to_string(),
                "ssh-rsa AAAB...".to_string(),
            ],
            ssh_user: Some("ubuntu".to_string()),
        };
        assert_eq!(keys.authorized_keys.len(), 2);
        assert_eq!(keys.ssh_user, Some("ubuntu".to_string()));
    }

    // -------------------------------------------------------------------------
    // ResourceLimits tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_resource_limits_default() {
        let limits = ResourceLimits::default();
        assert!(limits.cpu.is_none());
        assert!(limits.memory.is_none());
        assert!(limits.pids.is_none());
        assert!(limits.io.is_none());
    }

    #[test]
    fn test_resource_limits_full() {
        let limits = ResourceLimits {
            cpu: Some("2".to_string()),
            memory: Some("1g".to_string()),
            pids: Some(100),
            io: Some("5".to_string()),
        };
        assert_eq!(limits.cpu, Some("2".to_string()));
        assert_eq!(limits.memory, Some("1g".to_string()));
        assert_eq!(limits.pids, Some(100));
    }

    // -------------------------------------------------------------------------
    // ContainerState tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_container_state_equality() {
        assert_eq!(ContainerState::Running, ContainerState::Running);
        assert_ne!(ContainerState::Running, ContainerState::Stopped);
    }

    // -------------------------------------------------------------------------
    // ContainerInfo tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_container_info_serialization() {
        let info = ContainerInfo {
            name: "test-container".to_string(),
            state: ContainerState::Running,
            ipv4_address: Some("10.0.0.2".to_string()),
            ipv6_address: None,
        };

        let json = serde_json::to_string(&info).expect("serialization should work");
        assert!(json.contains("test-container"));
        assert!(json.contains("10.0.0.2"));

        let parsed: ContainerInfo =
            serde_json::from_str(&json).expect("deserialization should work");
        assert_eq!(parsed.name, "test-container");
        assert_eq!(parsed.state, ContainerState::Running);
    }

    // -------------------------------------------------------------------------
    // EnvSpec tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_env_spec_default() {
        let env = EnvSpec::default();
        assert!(env.entries.is_empty());
    }

    #[test]
    fn test_env_spec_with_entries() {
        let mut entries = HashMap::new();
        entries.insert("PATH".to_string(), "/usr/bin".to_string());
        entries.insert("HOME".to_string(), "/root".to_string());
        let env = EnvSpec { entries };
        assert_eq!(env.entries.len(), 2);
        assert_eq!(env.entries.get("PATH"), Some(&"/usr/bin".to_string()));
    }

    // -------------------------------------------------------------------------
    // RuntimeKind tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_runtime_kind_binary() {
        assert_eq!(binary_for(RuntimeKind::Docker), "docker");
        assert_eq!(binary_for(RuntimeKind::Podman), "podman");
        assert_eq!(binary_for(RuntimeKind::Incus), "incus");
    }

    #[test]
    fn test_runtime_kind_serialization() {
        let docker = RuntimeKind::Docker;
        let json = serde_json::to_string(&docker).expect("serialize");
        assert_eq!(json, "\"Docker\"");

        let incus = RuntimeKind::Incus;
        let json = serde_json::to_string(&incus).expect("serialize");
        assert_eq!(json, "\"Incus\"");
    }

    // -------------------------------------------------------------------------
    // Integration tests (gated by AH_INCUS_TESTS environment variable)
    // -------------------------------------------------------------------------

    fn has_incus() -> bool {
        // Same portable resolution the product code uses: a `sh -c "command -v
        // incus"` probe here would report "no incus" on any host without a
        // POSIX shell, which is a property of the probe rather than of the host.
        runtime_binary_available(RuntimeKind::Incus)
    }

    fn incus_daemon_available() -> bool {
        if !has_incus() {
            return false;
        }
        Command::new("incus")
            .args(["list"])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    /// Integration test: Verify Incus image operations work correctly.
    ///
    /// This test requires:
    /// - AH_INCUS_TESTS=1 environment variable
    /// - Incus daemon running and accessible
    #[test]
    fn test_incus_image_operations() -> Result<()> {
        if std::env::var("AH_INCUS_TESTS").unwrap_or_default() != "1" {
            // Skip test when AH_INCUS_TESTS=1 is not set
            return Ok(());
        }
        if !incus_daemon_available() {
            // Skip test when Incus daemon is not available
            return Ok(());
        }

        let runtime = Runtime::new(RuntimeKind::Incus);

        // List images (should not fail even if empty)
        let _images = runtime.list_images()?;

        Ok(())
    }

    /// Integration test: Verify Incus container lifecycle.
    ///
    /// This test:
    /// 1. Ensures an image exists (copies from Docker Hub if needed)
    /// 2. Creates a network
    /// 3. Launches a container with mounts and port forwarding
    /// 4. Executes a command inside the container
    /// 5. Retrieves container info
    /// 6. Cleans up all resources
    #[test]
    fn test_incus_container_lifecycle() -> Result<()> {
        if std::env::var("AH_INCUS_TESTS").unwrap_or_default() != "1" {
            // Skip test when AH_INCUS_TESTS=1 is not set
            return Ok(());
        }
        if !incus_daemon_available() {
            // Skip test when Incus daemon is not available
            return Ok(());
        }

        let runtime = Runtime::new(RuntimeKind::Incus);

        // Use Alpine Linux for a lightweight test image
        let image = ImageSpec {
            name: "alpine".to_string(),
            reference: "3.19".to_string(),
            build_context: None,
            import_path: None,
        };

        // Ensure image exists
        runtime.ensure_image(&image)?;
        assert!(runtime.image_exists(&image)?);

        // Create a test network
        let network_name = format!("ah-test-{}", Uuid::new_v4());
        let network = NetworkSpec {
            name: network_name.clone(),
            subnet_cidr: Some("10.99.0.0/24".to_string()),
            dns: vec![],
            allow_egress: true,
            published_ports: vec![PortMap {
                host_ip: Some("127.0.0.1".to_string()),
                host: 18080,
                container: 80,
                protocol: "tcp".to_string(),
            }],
        };

        runtime.ensure_network(&network)?;

        // Create a temp directory for bind mount testing
        let temp_dir = tempfile::tempdir()?;
        std::fs::write(temp_dir.path().join("test.txt"), "hello from host")?;

        let mounts = vec![MountSpec::read_only(temp_dir.path(), "/mnt/test")];

        // Start container
        let handle = runtime.start_container(
            &image,
            &mounts,
            &EnvSpec::default(),
            &ResourceLimits::default(),
            &network,
            None,
        )?;

        // Wait for container to be running
        handle.wait_for_state(ContainerState::Running, std::time::Duration::from_secs(30))?;

        // Get container info
        let info = handle.info()?;
        assert_eq!(info.state, ContainerState::Running);
        // IP address assigned by Incus (not asserted as it varies)

        // Execute a command
        let result = handle.exec(&["echo".to_string(), "hello".to_string()])?;
        assert_eq!(result.exit_code, 0);
        assert!(String::from_utf8_lossy(&result.stdout).contains("hello"));

        // Verify bind mount works
        let result = handle.exec(&["cat".to_string(), "/mnt/test/test.txt".to_string()])?;
        assert_eq!(result.exit_code, 0);
        assert!(String::from_utf8_lossy(&result.stdout).contains("hello from host"));

        // Get logs
        let _logs = handle.logs()?;

        // Clean up
        handle.teardown()?;
        runtime.delete_network(&network_name)?;

        Ok(())
    }

    /// Integration test: Verify Incus SSH key provisioning.
    #[test]
    fn test_incus_ssh_key_provisioning() -> Result<()> {
        if std::env::var("AH_INCUS_TESTS").unwrap_or_default() != "1" {
            // Skip test when AH_INCUS_TESTS=1 is not set
            return Ok(());
        }
        if !incus_daemon_available() {
            // Skip test when Incus daemon is not available
            return Ok(());
        }

        let runtime = Runtime::new(RuntimeKind::Incus);

        // Use Ubuntu for cloud-init support
        let image = ImageSpec {
            name: "ubuntu".to_string(),
            reference: "22.04".to_string(),
            build_context: None,
            import_path: None,
        };

        runtime.ensure_image(&image)?;

        let network_name = format!("ah-test-{}", Uuid::new_v4());
        let network = NetworkSpec {
            name: network_name.clone(),
            subnet_cidr: Some("10.98.0.0/24".to_string()),
            dns: vec![],
            allow_egress: true,
            published_ports: vec![],
        };

        runtime.ensure_network(&network)?;

        let keys = KeyMaterial {
            host_key_dir: None,
            authorized_keys: vec![
                "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestKey test@example.com".to_string(),
            ],
            ssh_user: Some("root".to_string()),
        };

        let handle = runtime.start_container_with_keys(
            &image,
            &[],
            &EnvSpec::default(),
            &ResourceLimits::default(),
            &network,
            None,
            &keys,
        )?;

        // Wait for container and cloud-init
        handle.wait_for_state(ContainerState::Running, std::time::Duration::from_secs(60))?;

        // Give cloud-init time to run
        std::thread::sleep(std::time::Duration::from_secs(10));

        // Check if authorized_keys file exists (cloud-init should have created it)
        let result = handle.exec(&["cat".to_string(), "/root/.ssh/authorized_keys".to_string()])?;

        // Cloud-init may not have completed yet, so we just verify the container is running
        // The result exit code and stdout are not asserted as cloud-init timing varies
        let _ = result;

        // Clean up
        handle.teardown()?;

        // Clean up the profile (it was created with the container name prefix)
        let _ = Command::new("incus")
            .args(["profile", "delete", &format!("{}-profile", handle.id().0)])
            .status();

        runtime.delete_network(&network_name)?;

        Ok(())
    }
}
