// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Docker/Podman container lifecycle manager.
//!
//! This module provides [`DockerContainerManager`], a concrete implementation of
//! [`ContainerLifecycle`] that manages containers via the Docker or Podman CLI.
//! It auto-detects which runtime is available on the host, preferring Docker
//! when both are present.
//!
//! ## Pause/Resume Strategy
//!
//! The manager attempts CRIU-based checkpoint/restore for pause/resume, which
//! preserves the full process state (memory, file descriptors, etc.). When CRIU
//! is not available (common in rootless setups or minimal Docker installations),
//! it falls back to the cgroups freezer mechanism (`docker pause`/`docker unpause`).
//!
//! See <https://criu.org/Docker> for details on Docker + CRIU integration.

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use std::collections::HashMap;
use std::io::Write;
use std::path::Path;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::lifecycle::{ContainerConfig, ContainerLifecycle, ContainerStatus, HealthCheck};
use crate::{ContainerId, MountMode, RuntimeKind};

/// Tracks whether a container was paused via CRIU checkpoint or cgroups freezer.
///
/// This distinction matters for resume: CRIU-checkpointed containers must be
/// restored with `docker start --checkpoint`, while cgroups-frozen containers
/// use `docker unpause`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PauseMethod {
    /// Container was paused via CRIU checkpoint (`docker checkpoint create`).
    Criu,
    /// Container was paused via cgroups freezer (`docker pause`).
    CgroupsFreezer,
}

/// Container lifecycle manager for Docker and Podman runtimes.
///
/// Uses the CLI (`docker` or `podman`) to manage containers. Detects the
/// available runtime at construction time via [`DockerContainerManager::detect`].
///
/// # Example
///
/// ```rust,no_run
/// use ah_container_runtime::docker::DockerContainerManager;
/// use ah_container_runtime::lifecycle::ContainerLifecycle;
///
/// # async fn example() -> anyhow::Result<()> {
/// let manager = DockerContainerManager::detect()?;
/// // Use manager.start(), manager.stop(), etc.
/// # Ok(())
/// # }
/// ```
pub struct DockerContainerManager {
    /// The detected container runtime (Docker or Podman).
    runtime: RuntimeKind,
    /// Tracks the pause method used for each container so we can resume correctly.
    /// Protected by a tokio RwLock for concurrent access from async contexts.
    pause_state: tokio::sync::RwLock<HashMap<String, PauseMethod>>,
}

impl std::fmt::Debug for DockerContainerManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DockerContainerManager")
            .field("runtime", &self.runtime)
            .finish()
    }
}

impl DockerContainerManager {
    /// Detect the available container runtime on this host.
    ///
    /// Probes for Docker first, then falls back to Podman. Returns an error
    /// if neither runtime is available.
    ///
    /// This performs a synchronous check (runs `docker info` / `podman info`)
    /// so it should be called during initialization, not in a hot path.
    pub fn detect() -> Result<Self> {
        // Try Docker first — it's the most common runtime.
        if runtime_available(RuntimeKind::Docker) {
            info!("detected Docker as container runtime");
            return Ok(Self {
                runtime: RuntimeKind::Docker,
                pause_state: tokio::sync::RwLock::new(HashMap::new()),
            });
        }

        // Fall back to Podman.
        if runtime_available(RuntimeKind::Podman) {
            info!("detected Podman as container runtime");
            return Ok(Self {
                runtime: RuntimeKind::Podman,
                pause_state: tokio::sync::RwLock::new(HashMap::new()),
            });
        }

        bail!("neither Docker nor Podman is available on this host")
    }

    /// Create a manager for a specific runtime kind.
    ///
    /// Unlike [`detect`](Self::detect), this does not probe the host. The caller
    /// is responsible for ensuring the runtime is available. Useful for tests
    /// that want to force a specific backend.
    pub fn new(runtime: RuntimeKind) -> Result<Self> {
        match runtime {
            RuntimeKind::Docker | RuntimeKind::Podman => Ok(Self {
                runtime,
                pause_state: tokio::sync::RwLock::new(HashMap::new()),
            }),
            RuntimeKind::Incus => {
                bail!(
                    "DockerContainerManager does not support Incus; use a dedicated Incus manager"
                )
            }
        }
    }

    /// Returns the runtime kind this manager is using.
    pub fn runtime_kind(&self) -> RuntimeKind {
        self.runtime
    }

    /// Returns the binary name for the active runtime ("docker" or "podman").
    fn bin(&self) -> &'static str {
        crate::binary_for(self.runtime)
    }

    /// Execute a CLI command asynchronously and return the full output.
    ///
    /// Uses `tokio::process::Command` so this is non-blocking. Logs the command
    /// at debug level for troubleshooting.
    async fn run_cmd(&self, args: &[&str]) -> Result<std::process::Output> {
        let bin = self.bin();
        let diagnostic_args = redact_command_args_for_diagnostics(args);
        debug!(runtime = bin, args = ?diagnostic_args, "running container command");

        let output = { runtime_cmd(bin).args(args).output().await }
            .with_context(|| format!("failed to execute `{bin}` with args {diagnostic_args:?}"))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let diagnostic_stderr = redact_command_output_for_diagnostics(args, &stderr);
            debug!(
                runtime = bin,
                args = ?diagnostic_args,
                exit_code = output.status.code(),
                stderr = %diagnostic_stderr.trim(),
                "command failed"
            );
        }

        Ok(output)
    }

    /// Execute a CLI command and return Ok(()) if it succeeds, or an error with
    /// the stderr output if it fails.
    async fn run_cmd_ok(&self, args: &[&str]) -> Result<()> {
        let output = self.run_cmd(args).await?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let diagnostic_args = redact_command_args_for_diagnostics(args);
            let diagnostic_stderr = redact_command_output_for_diagnostics(args, &stderr);
            bail!(
                "`{} {}` failed (exit {}): {}",
                self.bin(),
                diagnostic_args.join(" "),
                output.status.code().unwrap_or(-1),
                diagnostic_stderr.trim()
            );
        }
        Ok(())
    }

    /// Build the `docker run` argument list from a [`ContainerConfig`].
    ///
    /// Returns the generated container name and the full argument vector.
    fn build_run_args(
        &self,
        config: &ContainerConfig,
        env_file_path: Option<&Path>,
    ) -> (String, Vec<String>) {
        let name = config.name.clone().unwrap_or_else(|| format!("ah-{}", Uuid::new_v4()));

        let mut args: Vec<String> = vec![
            "run".to_string(),
            "-d".to_string(),
            "--name".to_string(),
            name.clone(),
        ];

        // Network configuration.
        if !config.network.allow_egress {
            // When egress is disallowed, use the "none" network for isolation.
            args.extend(["--network".to_string(), "none".to_string()]);
        } else {
            args.extend(["--network".to_string(), config.network.name.clone()]);
        }

        // Mounts.
        for m in &config.mounts {
            match &m.mode {
                MountMode::ReadOnly => {
                    args.push("-v".to_string());
                    args.push(format!("{}:{}:ro", m.source.display(), m.target.display()));
                }
                MountMode::ReadWrite => {
                    args.push("-v".to_string());
                    args.push(format!("{}:{}:rw", m.source.display(), m.target.display()));
                }
                MountMode::Tmpfs { .. } => {
                    args.push("--tmpfs".to_string());
                    args.push(m.target.display().to_string());
                }
                MountMode::Overlay { .. } => {
                    // Overlay mounts are not directly supported via the Docker CLI
                    // run shorthand; they require manual setup on the host side.
                    warn!(
                        target = %m.target.display(),
                        "overlay mount skipped — not supported via CLI shorthand"
                    );
                }
            }
        }

        // Published ports.
        for port in &config.network.published_ports {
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
            args.push("-p".to_string());
            args.push(spec);
        }

        // User mapping.
        if let Some(user) = &config.user {
            args.push("--user".to_string());
            args.push(format!("{}:{}", user.uid, user.gid));
        }

        // Resource limits.
        if let Some(cpu) = &config.limits.cpu {
            args.push("--cpus".to_string());
            args.push(cpu.clone());
        }
        if let Some(mem) = &config.limits.memory {
            args.push("--memory".to_string());
            args.push(mem.clone());
        }
        if let Some(pids) = config.limits.pids {
            args.push("--pids-limit".to_string());
            args.push(pids.to_string());
        }

        // Environment variables. Use an env-file instead of `-e KEY=VALUE`
        // so API keys and tokens do not appear in process argv or command
        // diagnostics while the Docker/Podman CLI starts.
        if let Some(path) = env_file_path {
            args.push("--env-file".to_string());
            args.push(path.display().to_string());
        }

        // Image reference (must be last before any CMD override).
        args.push(format!("{}:{}", config.image.name, config.image.reference));
        args.extend(config.command.iter().cloned());

        (name, args)
    }

    /// Check whether CRIU-based checkpointing is available for this runtime.
    ///
    /// Runs `docker checkpoint --help` and checks if the command is recognized.
    /// CRIU is typically only available in Docker with experimental features enabled
    /// and the `criu` package installed on the host.
    ///
    /// See <https://docs.docker.com/reference/cli/docker/checkpoint/> for details.
    async fn criu_available(&self) -> bool {
        // Podman uses a different checkpoint mechanism but supports the same CLI.
        // See <https://podman.io/docs/checkpoint> for Podman CRIU integration.
        let result = self.run_cmd(&["checkpoint", "--help"]).await;
        match result {
            Ok(output) => output.status.success(),
            Err(_) => false,
        }
    }
}

#[async_trait]
impl ContainerLifecycle for DockerContainerManager {
    /// Start a container using `docker run -d` with the specified configuration.
    ///
    /// The container is started in detached mode. The container name is either
    /// taken from `config.name` or generated as `ah-<uuid>`.
    async fn start(&self, config: &ContainerConfig) -> Result<ContainerId> {
        let env_file = write_container_env_file(&config.environment)?;
        let (name, args) = self.build_run_args(config, env_file.as_ref().map(|f| f.path()));
        let args_refs: Vec<&str> = args.iter().map(String::as_str).collect();

        info!(
            container_name = %name,
            runtime = self.bin(),
            "starting container"
        );

        let output = self.run_cmd(&args_refs).await?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let diagnostic_stderr = redact_command_output_for_diagnostics(&args_refs, &stderr);
            bail!(
                "failed to start container {name}: `{} run` returned exit {}: {stderr}",
                self.bin(),
                output.status.code().unwrap_or(-1),
                stderr = diagnostic_stderr,
            );
        }

        info!(container_name = %name, "container started successfully");
        Ok(ContainerId(name))
    }

    /// Stop a container with `docker stop` (graceful SIGTERM + timeout), then
    /// remove it with `docker rm` to clean up resources.
    ///
    /// This is idempotent: if the container is already stopped or doesn't exist,
    /// the rm step will still attempt cleanup.
    async fn stop(&self, id: &ContainerId) -> Result<()> {
        info!(container = %id.0, runtime = self.bin(), "stopping container");

        // Graceful stop with a 10-second timeout before SIGKILL.
        let stop_result = self.run_cmd(&["stop", "-t", "10", &id.0]).await;
        match stop_result {
            Ok(output) if output.status.success() => {
                debug!(container = %id.0, "container stopped gracefully");
            }
            Ok(output) => {
                let stderr = String::from_utf8_lossy(&output.stderr);
                warn!(
                    container = %id.0,
                    stderr = %stderr.trim(),
                    "stop command returned non-zero, attempting rm anyway"
                );
            }
            Err(e) => {
                warn!(
                    container = %id.0,
                    error = %e,
                    "stop command failed, attempting rm anyway"
                );
            }
        }

        // Remove the container to free resources.
        let rm_result = self.run_cmd(&["rm", "-f", &id.0]).await;
        match rm_result {
            Ok(output) if output.status.success() => {
                debug!(container = %id.0, "container removed");
            }
            Ok(output) => {
                let stderr = String::from_utf8_lossy(&output.stderr);
                // Not fatal — container may already be gone.
                warn!(
                    container = %id.0,
                    stderr = %stderr.trim(),
                    "rm returned non-zero (container may already be removed)"
                );
            }
            Err(e) => {
                warn!(container = %id.0, error = %e, "rm command failed");
            }
        }

        // Clean up pause state tracking.
        self.pause_state.write().await.remove(&id.0);

        Ok(())
    }

    /// Pause a container, preferring CRIU checkpoint when available.
    ///
    /// The pause method used is recorded internally so that [`resume`](Self::resume)
    /// can use the matching restore mechanism.
    ///
    /// ## Fallback Strategy
    ///
    /// 1. Try `docker checkpoint create <id> <checkpoint-name>` (CRIU).
    /// 2. If CRIU is unavailable, fall back to `docker pause <id>` (cgroups freezer).
    ///
    /// The cgroups freezer approach is lighter-weight but does not preserve
    /// process state across daemon restarts.
    async fn pause(&self, id: &ContainerId) -> Result<()> {
        info!(container = %id.0, runtime = self.bin(), "pausing container");

        // Attempt CRIU checkpoint first.
        if self.criu_available().await {
            let checkpoint_name = format!("ahcp-{}", &id.0);
            let result = self.run_cmd(&["checkpoint", "create", &id.0, &checkpoint_name]).await;

            match result {
                Ok(output) if output.status.success() => {
                    info!(
                        container = %id.0,
                        checkpoint = %checkpoint_name,
                        "container checkpointed via CRIU"
                    );
                    self.pause_state.write().await.insert(id.0.clone(), PauseMethod::Criu);
                    return Ok(());
                }
                Ok(output) => {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    warn!(
                        container = %id.0,
                        stderr = %stderr.trim(),
                        "CRIU checkpoint failed, falling back to cgroups freezer"
                    );
                }
                Err(e) => {
                    warn!(
                        container = %id.0,
                        error = %e,
                        "CRIU checkpoint failed, falling back to cgroups freezer"
                    );
                }
            }
        } else {
            debug!(
                container = %id.0,
                "CRIU not available, using cgroups freezer"
            );
        }

        // Fallback: cgroups freezer via `docker pause`.
        self.run_cmd_ok(&["pause", &id.0])
            .await
            .with_context(|| format!("failed to pause container {}", id.0))?;

        info!(container = %id.0, "container paused via cgroups freezer");
        self.pause_state.write().await.insert(id.0.clone(), PauseMethod::CgroupsFreezer);

        Ok(())
    }

    /// Resume a previously paused container.
    ///
    /// Uses the matching restore mechanism for how the container was paused:
    /// - CRIU: `docker start --checkpoint <name> <id>`
    /// - cgroups freezer: `docker unpause <id>`
    ///
    /// If the pause method is unknown (e.g. the manager was recreated), defaults
    /// to `docker unpause`.
    async fn resume(&self, id: &ContainerId) -> Result<()> {
        info!(container = %id.0, runtime = self.bin(), "resuming container");

        let method = self.pause_state.read().await.get(&id.0).copied().unwrap_or_else(|| {
            // If we don't know how it was paused, try unpause (most common).
            warn!(
                container = %id.0,
                "unknown pause method, defaulting to cgroups unpause"
            );
            PauseMethod::CgroupsFreezer
        });

        match method {
            PauseMethod::Criu => {
                let checkpoint_name = format!("ahcp-{}", &id.0);
                self.run_cmd_ok(&["start", "--checkpoint", &checkpoint_name, &id.0])
                    .await
                    .with_context(|| {
                        format!("failed to restore container {} from CRIU checkpoint", id.0)
                    })?;
                info!(
                    container = %id.0,
                    checkpoint = %checkpoint_name,
                    "container restored from CRIU checkpoint"
                );
            }
            PauseMethod::CgroupsFreezer => {
                self.run_cmd_ok(&["unpause", &id.0])
                    .await
                    .with_context(|| format!("failed to unpause container {}", id.0))?;
                info!(container = %id.0, "container unpaused via cgroups freezer");
            }
        }

        // Clean up the pause state — the container is running again.
        self.pause_state.write().await.remove(&id.0);

        Ok(())
    }

    /// Check whether a container is running by inspecting its state.
    ///
    /// Uses `docker inspect --format '{{.State.Status}}'` to query the runtime
    /// status of the container. Maps the Docker status strings to our
    /// [`ContainerStatus`] enum.
    ///
    /// Docker/Podman status values:
    /// - "running" -> [`ContainerStatus::Running`]
    /// - "paused" -> [`ContainerStatus::Paused`]
    /// - "exited", "dead", "removing" -> [`ContainerStatus::Stopped`]
    /// - "created", "restarting" -> [`ContainerStatus::Unknown`]
    ///
    /// See <https://docs.docker.com/reference/cli/docker/container/inspect/>
    async fn is_running(&self, id: &ContainerId) -> Result<HealthCheck> {
        debug!(container = %id.0, runtime = self.bin(), "checking container health");

        let output = self
            .run_cmd(&["inspect", "--format", "{{.State.Status}}", &id.0])
            .await
            .with_context(|| format!("failed to inspect container {}", id.0))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            // If inspect fails, the container likely doesn't exist.
            return Ok(HealthCheck {
                status: ContainerStatus::Stopped,
                message: Some(format!("inspect failed: {}", stderr.trim())),
            });
        }

        let raw_status = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let (status, message) = parse_container_status(&raw_status);

        debug!(
            container = %id.0,
            raw_status = %raw_status,
            parsed_status = ?status,
            "container health check complete"
        );

        Ok(HealthCheck { status, message })
    }
}

/// Parse a Docker/Podman container status string into our enum representation.
///
/// See <https://docs.docker.com/reference/cli/docker/container/ls/> for the
/// full list of possible status values.
fn parse_container_status(raw: &str) -> (ContainerStatus, Option<String>) {
    match raw {
        "running" => (ContainerStatus::Running, None),
        "paused" => (ContainerStatus::Paused, None),
        "exited" => (
            ContainerStatus::Stopped,
            Some("container exited".to_string()),
        ),
        "dead" => (
            ContainerStatus::Stopped,
            Some("container is dead".to_string()),
        ),
        "removing" => (
            ContainerStatus::Stopped,
            Some("container is being removed".to_string()),
        ),
        "created" => (
            ContainerStatus::Unknown,
            Some("container created but not started".to_string()),
        ),
        "restarting" => (
            ContainerStatus::Unknown,
            Some("container is restarting".to_string()),
        ),
        other => (
            ContainerStatus::Unknown,
            Some(format!("unrecognized status: {other}")),
        ),
    }
}

const REDACTED_VALUE: &str = "[REDACTED]";
const REDACTED_ENV_FILE: &str = "[REDACTED_ENV_FILE]";

fn write_container_env_file(
    environment: &HashMap<String, String>,
) -> Result<Option<tempfile::NamedTempFile>> {
    if environment.is_empty() {
        return Ok(None);
    }

    let mut file = tempfile::Builder::new()
        .prefix("ah-container-env-")
        .tempfile()
        .context("failed to create temporary container env file")?;

    for (key, value) in environment {
        validate_env_file_entry(key, value)?;
        writeln!(file, "{key}={value}")
            .with_context(|| format!("failed to write container env entry {key:?}"))?;
    }
    file.flush().context("failed to flush temporary container env file")?;

    Ok(Some(file))
}

fn validate_env_file_entry(key: &str, value: &str) -> Result<()> {
    if key.is_empty() || key.chars().any(|ch| matches!(ch, '=' | '\0' | '\n' | '\r')) {
        bail!(
            "container environment variable name {key:?} cannot be encoded safely in Docker env-file"
        );
    }
    if value.chars().any(|ch| matches!(ch, '\0' | '\n' | '\r')) {
        bail!(
            "container environment variable {key:?} contains a newline or NUL byte and cannot be encoded safely in Docker env-file"
        );
    }
    Ok(())
}

fn redact_command_args_for_diagnostics(args: &[&str]) -> Vec<String> {
    let mut redacted = Vec::with_capacity(args.len());
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "-e" | "--env" => {
                redacted.push(args[i].to_string());
                if let Some(value) = args.get(i + 1) {
                    redacted.push(redact_env_assignment_for_diagnostics(value));
                    i += 2;
                } else {
                    i += 1;
                }
            }
            "--env-file" => {
                redacted.push(args[i].to_string());
                if args.get(i + 1).is_some() {
                    redacted.push(REDACTED_ENV_FILE.to_string());
                    i += 2;
                } else {
                    i += 1;
                }
            }
            arg if arg.starts_with("--env=") => {
                let assignment = arg.trim_start_matches("--env=");
                redacted.push(format!(
                    "--env={}",
                    redact_env_assignment_for_diagnostics(assignment)
                ));
                i += 1;
            }
            arg if arg.starts_with("--env-file=") => {
                redacted.push(format!("--env-file={REDACTED_ENV_FILE}"));
                i += 1;
            }
            arg => {
                redacted.push(arg.to_string());
                i += 1;
            }
        }
    }
    redacted
}

fn redact_command_output_for_diagnostics(args: &[&str], output: &str) -> String {
    let sensitive_values = sensitive_env_values_from_args(args);
    redact_values(output, &sensitive_values)
}

fn sensitive_env_values_from_args(args: &[&str]) -> Vec<String> {
    let mut values = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "-e" | "--env" => {
                if let Some(value) = args.get(i + 1) {
                    collect_sensitive_env_assignment_value(value, &mut values);
                    i += 2;
                } else {
                    i += 1;
                }
            }
            arg if arg.starts_with("--env=") => {
                collect_sensitive_env_assignment_value(
                    arg.trim_start_matches("--env="),
                    &mut values,
                );
                i += 1;
            }
            _ => i += 1,
        }
    }
    values
}

fn collect_sensitive_env_assignment_value(assignment: &str, values: &mut Vec<String>) {
    let Some((key, value)) = assignment.split_once('=') else {
        return;
    };
    if !value.is_empty() && is_sensitive_env_value(key, value) {
        values.push(value.to_string());
    }
}

fn redact_env_assignment_for_diagnostics(assignment: &str) -> String {
    let Some((key, value)) = assignment.split_once('=') else {
        return assignment.to_string();
    };
    if is_sensitive_env_value(key, value) {
        format!("{key}={REDACTED_VALUE}")
    } else {
        assignment.to_string()
    }
}

fn redact_values(output: &str, values: &[String]) -> String {
    let mut redacted = output.to_string();
    for value in values {
        if !value.is_empty() {
            redacted = redacted.replace(value, REDACTED_VALUE);
        }
    }
    redacted
}

fn is_sensitive_env_value(key: &str, value: &str) -> bool {
    is_sensitive_env_key(key) || looks_like_secret(value)
}

fn is_sensitive_env_key(key: &str) -> bool {
    let mut normalized = String::with_capacity(key.len());
    for ch in key.chars() {
        if ch.is_ascii_alphanumeric() {
            normalized.push(ch.to_ascii_lowercase());
        }
    }

    normalized.contains("secret")
        || normalized.contains("token")
        || normalized.contains("password")
        || normalized.contains("passwd")
        || normalized.contains("credential")
        || normalized.contains("apikey")
        || normalized.contains("authorization")
        || normalized.ends_with("privatekey")
        || normalized.ends_with("accesskey")
}

fn looks_like_secret(value: &str) -> bool {
    let value = value.trim();
    value.starts_with("sk-")
        || value.starts_with("sk_")
        || value.starts_with("sk_live_")
        || value.starts_with("sk-proj-")
        || value.starts_with("xoxb-")
        || value.starts_with("xoxp-")
        || value.starts_with("ghp_")
        || value.starts_with("gho_")
        || value.starts_with("github_pat_")
        || value.starts_with("glpat-")
        || (value.starts_with("eyJ") && value.matches('.').count() >= 2)
}

/// The runtime CLI for a container operation. It works for the server, which
/// does not vouch for it or its CLI plugins, so it inherits none of the
/// server's secrets.
fn runtime_cmd(bin: &str) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(bin);
    ah_proc_contain::server_secrets::scrub_tokio(&mut command);
    command
}

/// The runtime CLI for the availability probe; see [`runtime_cmd`].
fn runtime_probe_command(bin: &str) -> std::process::Command {
    let mut command = std::process::Command::new(bin);
    ah_proc_contain::server_secrets::scrub_std(&mut command);
    command
}

/// Check whether a container runtime binary is available and functional.
///
/// Runs `<runtime> info` to verify the runtime is not only installed but
/// also has a running daemon (important for Docker which needs dockerd).
fn runtime_available(kind: RuntimeKind) -> bool {
    runtime_probe_command(crate::binary_for(kind))
        .arg("info")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Read from the built command, because the gate that watches a live
    /// server's processes only sees the runtime calls its scenario happens to make.
    #[test]
    fn the_runtime_cli_inherits_no_server_secret() {
        for name in ah_proc_contain::server_secrets::SERVER_SECRET_ENV_VARS {
            let key = std::ffi::OsStr::new(name);
            let operation = runtime_cmd("docker");
            assert!(
                operation.as_std().get_envs().any(|(k, v)| k == key && v.is_none()),
                "a container operation inherits {name}"
            );
            let probe = runtime_probe_command("docker");
            assert!(
                probe.get_envs().any(|(k, v)| k == key && v.is_none()),
                "the availability probe inherits {name}"
            );
        }
    }

    #[test]
    fn test_parse_container_status_known_values() {
        assert_eq!(
            parse_container_status("running"),
            (ContainerStatus::Running, None)
        );
        assert_eq!(
            parse_container_status("paused"),
            (ContainerStatus::Paused, None)
        );
        let (status, msg) = parse_container_status("exited");
        assert_eq!(status, ContainerStatus::Stopped);
        assert!(msg.is_some());
    }

    #[test]
    fn test_parse_container_status_unknown() {
        let (status, msg) = parse_container_status("something-unexpected");
        assert_eq!(status, ContainerStatus::Unknown);
        assert!(msg.unwrap().contains("unrecognized"));
    }

    #[test]
    fn test_build_run_args_basic() {
        use crate::{ImageSpec, NetworkSpec, ResourceLimits};

        // We can construct a manager without runtime detection for unit tests.
        let mgr = DockerContainerManager {
            runtime: RuntimeKind::Docker,
            pause_state: tokio::sync::RwLock::new(HashMap::new()),
        };

        let config = ContainerConfig {
            image: ImageSpec {
                name: "alpine".to_string(),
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
                allow_egress: true,
                published_ports: vec![],
            },
            environment: HashMap::new(),
            limits: ResourceLimits::default(),
            user: None,
            name: Some("test-ctr".to_string()),
            runtime: RuntimeKind::Docker,
        };

        let (name, args) = mgr.build_run_args(&config, None);
        assert_eq!(name, "test-ctr");
        assert!(args.contains(&"run".to_string()));
        assert!(args.contains(&"-d".to_string()));
        assert!(args.contains(&"test-ctr".to_string()));
        assert!(args.contains(&"alpine:latest".to_string()));
        assert!(args.contains(&"test-net".to_string()));
    }

    #[test]
    fn test_build_run_args_command_override_after_image_preserves_boundaries() {
        use crate::{ImageSpec, NetworkSpec, ResourceLimits};

        let mgr = DockerContainerManager {
            runtime: RuntimeKind::Docker,
            pause_state: tokio::sync::RwLock::new(HashMap::new()),
        };

        let command = vec![
            "sh".to_string(),
            "-c".to_string(),
            "printf '%s\n' \"$AH_VALUE\" && sleep 1".to_string(),
        ];
        let config = ContainerConfig {
            image: ImageSpec {
                name: "alpine".to_string(),
                reference: "latest".to_string(),
                build_context: None,
                import_path: None,
            },
            command: command.clone(),
            mounts: vec![],
            network: NetworkSpec {
                name: "test-net".to_string(),
                subnet_cidr: None,
                dns: vec![],
                allow_egress: true,
                published_ports: vec![],
            },
            environment: HashMap::new(),
            limits: ResourceLimits::default(),
            user: None,
            name: Some("test-ctr".to_string()),
            runtime: RuntimeKind::Docker,
        };

        let (_name, args) = mgr.build_run_args(&config, None);
        let image_idx = args
            .iter()
            .position(|arg| arg == "alpine:latest")
            .expect("image reference should be present");

        assert_eq!(
            &args[image_idx + 1..],
            command.as_slice(),
            "command override must be appended after the image as exact argv elements"
        );
    }

    #[test]
    fn test_build_run_args_generates_uuid_name() {
        use crate::{ImageSpec, NetworkSpec, ResourceLimits};

        let mgr = DockerContainerManager {
            runtime: RuntimeKind::Docker,
            pause_state: tokio::sync::RwLock::new(HashMap::new()),
        };

        let config = ContainerConfig {
            image: ImageSpec {
                name: "alpine".to_string(),
                reference: "3.18".to_string(),
                build_context: None,
                import_path: None,
            },
            command: vec![],
            mounts: vec![],
            network: NetworkSpec {
                name: "bridge".to_string(),
                subnet_cidr: None,
                dns: vec![],
                allow_egress: true,
                published_ports: vec![],
            },
            environment: HashMap::new(),
            limits: ResourceLimits::default(),
            user: None,
            name: None, // No name specified — should generate one.
            runtime: RuntimeKind::Docker,
        };

        let (name, _args) = mgr.build_run_args(&config, None);
        assert!(
            name.starts_with("ah-"),
            "generated name should start with 'ah-', got: {name}"
        );
    }

    #[test]
    fn test_build_run_args_with_limits_and_env() {
        use crate::{ImageSpec, NetworkSpec, ResourceLimits};

        let mgr = DockerContainerManager {
            runtime: RuntimeKind::Podman,
            pause_state: tokio::sync::RwLock::new(HashMap::new()),
        };

        let mut env = HashMap::new();
        env.insert("MY_VAR".to_string(), "hello".to_string());

        let config = ContainerConfig {
            image: ImageSpec {
                name: "ubuntu".to_string(),
                reference: "22.04".to_string(),
                build_context: None,
                import_path: None,
            },
            command: vec![],
            mounts: vec![],
            network: NetworkSpec {
                name: "mynet".to_string(),
                subnet_cidr: None,
                dns: vec![],
                allow_egress: true,
                published_ports: vec![],
            },
            environment: env,
            limits: ResourceLimits {
                cpu: Some("2".to_string()),
                memory: Some("512m".to_string()),
                pids: Some(100),
                io: None,
            },
            user: None,
            name: Some("limited-ctr".to_string()),
            runtime: RuntimeKind::Podman,
        };

        let env_file = tempfile::NamedTempFile::new().expect("env file");
        let (_name, args) = mgr.build_run_args(&config, Some(env_file.path()));

        // Verify limits are present.
        assert!(args.contains(&"--cpus".to_string()));
        assert!(args.contains(&"2".to_string()));
        assert!(args.contains(&"--memory".to_string()));
        assert!(args.contains(&"512m".to_string()));
        assert!(args.contains(&"--pids-limit".to_string()));
        assert!(args.contains(&"100".to_string()));

        // Verify env is passed through an env-file path rather than inline
        // KEY=VALUE argv entries.
        assert!(args.contains(&"--env-file".to_string()));
        assert!(args.iter().all(|arg| !arg.contains("MY_VAR=hello")));
    }

    #[test]
    fn test_build_run_args_uses_env_file_without_secret_values() {
        use crate::{ImageSpec, NetworkSpec, ResourceLimits};

        let mgr = DockerContainerManager {
            runtime: RuntimeKind::Docker,
            pause_state: tokio::sync::RwLock::new(HashMap::new()),
        };
        let api_key = "sk-proj-review-secret-1234567890";
        let env_file = tempfile::NamedTempFile::new().expect("env file");

        let config = ContainerConfig {
            image: ImageSpec {
                name: "alpine".to_string(),
                reference: "latest".to_string(),
                build_context: None,
                import_path: None,
            },
            command: vec![],
            mounts: vec![],
            network: NetworkSpec {
                name: "bridge".to_string(),
                subnet_cidr: None,
                dns: vec![],
                allow_egress: true,
                published_ports: vec![],
            },
            environment: HashMap::from([("OPENAI_API_KEY".to_string(), api_key.to_string())]),
            limits: ResourceLimits::default(),
            user: None,
            name: Some("test-ctr".to_string()),
            runtime: RuntimeKind::Docker,
        };

        let (_name, args) = mgr.build_run_args(&config, Some(env_file.path()));

        assert!(args.contains(&"--env-file".to_string()));
        assert!(
            args.iter().all(|arg| !arg.contains(api_key)),
            "container env values must not be placed in docker run argv: {args:?}"
        );
        assert!(
            args.iter().all(|arg| !arg.contains("OPENAI_API_KEY=")),
            "container env assignments must be carried by env-file, not argv: {args:?}"
        );
    }

    #[test]
    fn test_container_env_file_rejects_newline_injection() {
        let env = HashMap::from([(
            "OPENAI_API_KEY".to_string(),
            "sk-proj-review-secret-1234567890\nINJECTED=value".to_string(),
        )]);

        let err = write_container_env_file(&env)
            .expect_err("newline-bearing env values must not be encoded");

        assert!(
            err.to_string().contains("cannot be encoded safely"),
            "error should explain safe env-file encoding: {err}"
        );
        assert!(
            !err.to_string().contains("sk-proj-review-secret"),
            "validation errors must not echo secret values: {err}"
        );
    }

    #[test]
    fn test_command_diagnostics_redact_secret_env_args_and_env_file_paths() {
        let secret = "sk-proj-review-secret-1234567890";
        let args = [
            "run",
            "-e",
            "OPENAI_API_KEY=sk-proj-review-secret-1234567890",
            "--env=GITHUB_TOKEN=ghp_reviewsecret1234567890",
            "--env-file",
            "/tmp/ah-container-env-sensitive",
            "alpine:latest",
        ];

        let redacted_args = redact_command_args_for_diagnostics(&args);
        let rendered = redacted_args.join(" ");
        assert!(!rendered.contains(secret));
        assert!(!rendered.contains("ghp_reviewsecret"));
        assert!(!rendered.contains("/tmp/ah-container-env-sensitive"));
        assert!(rendered.contains("OPENAI_API_KEY=[REDACTED]"));
        assert!(rendered.contains("GITHUB_TOKEN=[REDACTED]"));
        assert!(rendered.contains(REDACTED_ENV_FILE));

        let stderr = format!("runtime echoed OPENAI_API_KEY={secret}");
        let redacted_stderr = redact_command_output_for_diagnostics(&args, &stderr);
        assert!(!redacted_stderr.contains(secret));
        assert!(redacted_stderr.contains(REDACTED_VALUE));
    }

    #[test]
    fn test_build_run_args_no_egress_uses_none_network() {
        use crate::{ImageSpec, NetworkSpec, ResourceLimits};

        let mgr = DockerContainerManager {
            runtime: RuntimeKind::Docker,
            pause_state: tokio::sync::RwLock::new(HashMap::new()),
        };

        let config = ContainerConfig {
            image: ImageSpec {
                name: "alpine".to_string(),
                reference: "latest".to_string(),
                build_context: None,
                import_path: None,
            },
            command: vec![],
            mounts: vec![],
            network: NetworkSpec {
                name: "ignored".to_string(),
                subnet_cidr: None,
                dns: vec![],
                allow_egress: false,
                published_ports: vec![],
            },
            environment: HashMap::new(),
            limits: ResourceLimits::default(),
            user: None,
            name: Some("isolated".to_string()),
            runtime: RuntimeKind::Docker,
        };

        let (_name, args) = mgr.build_run_args(&config, None);

        // When egress is disallowed, the network should be "none".
        let net_idx = args.iter().position(|a| a == "--network").unwrap();
        assert_eq!(args[net_idx + 1], "none");
    }

    #[test]
    fn test_new_rejects_incus() {
        let result = DockerContainerManager::new(RuntimeKind::Incus);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("does not support Incus"));
    }
}
