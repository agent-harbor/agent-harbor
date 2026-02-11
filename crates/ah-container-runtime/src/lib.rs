// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Container runtime abstraction shared between harnesses, sandbox profiles, and devcontainers.
//!
//! This crate is intentionally small for now: it defines the data structures and
//! error surface needed by both the M4 container harness and the production
//! container sandbox profile. Concrete runtime backends (docker/podman/incus)
//! will be wired in incrementally, preserving a stable API for callers.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use thiserror::Error;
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct KeyMaterial {
    /// Path to persistent host key material on the host (bind mounted).
    pub host_key_dir: Option<PathBuf>,
    /// Public keys granted access (usually injected as authorized_keys).
    pub authorized_keys: Vec<String>,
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
    /// Execute a command inside the container (placeholder until backends land).
    pub fn exec(&self, _cmd: &[String]) -> Result<ExecResult> {
        exec_in_container(&self.runtime, &self.id, _cmd)
    }

    /// Copy a host path into the container.
    pub fn copy_in(&self, _src: &Path, _dst: &Path) -> Result<()> {
        copy_into_container(&self.runtime, &self.id, _src, _dst)
    }

    /// Copy from container to host.
    pub fn copy_out(&self, _src: &Path, _dst: &Path) -> Result<()> {
        copy_from_container(&self.runtime, &self.id, _src, _dst)
    }

    /// Restart the container.
    pub fn restart(&self) -> Result<()> {
        restart_container(&self.runtime, &self.id)
    }

    /// Stop the container without removing it (can be restarted later).
    pub fn stop(&self) -> Result<()> {
        stop_container(&self.runtime, &self.id)
    }

    /// Stream logs; currently unimplemented.
    pub fn logs(&self) -> Result<()> {
        logs_container(&self.runtime, &self.id)
    }

    /// Stop and clean up the container.
    pub fn teardown(&self) -> Result<()> {
        teardown_container(&self.runtime, &self.id)
    }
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

    /// Ensure the image exists (build/pull/import). Currently unimplemented.
    pub fn ensure_image(&self, _image: &ImageSpec) -> Result<()> {
        ensure_image_cli(self.kind, _image)
    }

    /// Create or reuse a network per spec.
    pub fn ensure_network(&self, _net: &NetworkSpec) -> Result<()> {
        ensure_network_cli(self.kind, _net)
    }

    /// Start a container and return a handle.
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
}

// ---- CLI helpers (minimal, docker/podman today; incus unimplemented) ----

fn binary_for(kind: RuntimeKind) -> &'static str {
    match kind {
        RuntimeKind::Docker => "docker",
        RuntimeKind::Podman => "podman",
        RuntimeKind::Incus => "incus",
    }
}

fn ensure_available(kind: RuntimeKind) -> Result<&'static str> {
    let bin = binary_for(kind);
    let ok = Command::new("sh")
        .arg("-c")
        .arg(format!("command -v {bin}"))
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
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
        let alias = image_alias(image);
        let name = format!("ah-{}", Uuid::new_v4());
        let mut launch = Command::new(bin);
        launch.args(["launch", &alias, &name, "--network", &network.name]);
        let status = launch.status()?;
        if !status.success() {
            bail!("{bin} launch failed")
        }
        for (idx, m) in mounts.iter().enumerate() {
            match m.mode {
                MountMode::ReadOnly | MountMode::ReadWrite => {
                    let mut dev = Command::new(bin);
                    dev.args([
                        "config",
                        "device",
                        "add",
                        &name,
                        &format!("disk{idx}"),
                        "disk",
                        &format!("source={}", m.source.display()),
                        &format!("path={}", m.target.display()),
                    ]);
                    if matches!(m.mode, MountMode::ReadOnly) {
                        dev.arg("readonly=true");
                    }
                    let status = dev.status()?;
                    if !status.success() {
                        bail!("{bin} device add failed")
                    }
                }
                MountMode::Tmpfs { .. } => {
                    // Not yet supported via incus CLI disk devices.
                }
                MountMode::Overlay { .. } => {
                    // Overlay not supported via simple incus device add; skip.
                }
            }
        }

        if let Some(user) = user {
            let status = Command::new(bin)
                .args([
                    "config",
                    "set",
                    &name,
                    "raw.idmap",
                    &format!("both {}/{} {}:{}", user.uid, user.gid, user.uid, user.gid),
                ])
                .status()?;
            if !status.success() {
                bail!("{bin} set raw.idmap failed")
            }
        }
        for (k, v) in &env.entries {
            let status = Command::new(bin)
                .args(["config", "set", &name, &format!("environment.{}", k), v])
                .status()?;
            if !status.success() {
                bail!("{bin} set env failed")
            }
        }
        if let Some(mem) = &limits.memory {
            let status = Command::new(bin)
                .args(["config", "set", &name, "limits.memory", mem])
                .status()?;
            if !status.success() {
                bail!("{bin} set memory failed")
            }
        }
        if let Some(cpu) = &limits.cpu {
            let status =
                Command::new(bin).args(["config", "set", &name, "limits.cpu", cpu]).status()?;
            if !status.success() {
                bail!("{bin} set cpu failed")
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
                bail!("{bin} set processes failed")
            }
        }

        return Ok(ContainerHandle {
            id: ContainerId(name),
            runtime: kind,
        });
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
        cmd.output()?
    } else {
        let mut cmd = Command::new(bin);
        cmd.arg("exec").arg(&id.0);
        for part in cmdline {
            cmd.arg(part);
        }
        cmd.output()?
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

fn logs_container(kind: &RuntimeKind, id: &ContainerId) -> Result<()> {
    let bin = ensure_available(*kind)?;
    let status = Command::new(bin).args(["logs", &id.0]).status()?;
    if !status.success() {
        bail!("{bin} logs failed")
    }
    Ok(())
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

fn image_alias(image: &ImageSpec) -> String {
    format!(
        "{}-{}",
        image.name.replace('/', "-"),
        image.reference.replace(':', "-"),
    )
}
