// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Devcontainer lifecycle manager.
//!
//! Wraps [`DockerContainerManager`] from [`ah_container_runtime`] to provide a
//! higher-level interface for managing development containers defined by
//! `devcontainer.json` files. Handles image building, container startup with
//! correct mounts/env/ports, command execution, file transfer, and cleanup.
//!
//! ## REST Access Point
//!
//! The manager always ensures that the REST access point port (default 9080)
//! is published from the container to the host. This enables the host
//! orchestrator to communicate with agents running inside the devcontainer.
//!
//! ## Cleanup
//!
//! The [`Drop`] implementation performs best-effort synchronous cleanup by
//! forcibly removing the container. This ensures containers don't leak even
//! if the manager is dropped during a panic or unexpected process exit.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use ah_container_runtime::docker::DockerContainerManager;
use ah_container_runtime::lifecycle::{ContainerConfig, ContainerLifecycle, HealthCheck};
use ah_container_runtime::{
    ContainerId, ImageSpec, MountMode, MountSpec, NetworkSpec, PortMap, ResourceLimits, RuntimeKind,
};
use anyhow::{Context, Result, bail};
use tracing::{debug, info, warn};

use crate::config::{CommandSpec, DevcontainerConfig, MountEntry};
use crate::diagnostics::command_summary_for_diagnostics;

/// Default port for the Agent Harbor REST access point inside containers.
///
/// This port is always forwarded from the container to the host so the
/// orchestrator can reach the agent's REST API.
const DEFAULT_ACCESS_POINT_PORT: u16 = 9080;

/// How the host workspace path is exposed inside the devcontainer.
///
/// The default is [`WorkspaceMountMode::ReadOnlySource`]. Agent-managed
/// devcontainers should copy source into a container-local workspace before
/// running Linux build tools so build artifacts cannot be written through to a
/// host source tree by accident. Callers that intentionally want an in-place
/// writable bind mount must opt in with
/// [`DevcontainerManager::with_in_place_workspace`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WorkspaceMountMode {
    /// Mount the host workspace at `/workspace` read-only.
    #[default]
    ReadOnlySource,

    /// Mount the host workspace at `/workspace` read-write.
    ///
    /// This mode is rejected on macOS and Windows hosts because Linux
    /// containers can write build artifacts and permissions metadata into host
    /// filesystems whose semantics differ from the container filesystem.
    InPlaceReadWrite,
}

/// Host interface used for devcontainer port publishing.
///
/// The in-container access point can bind broadly inside the container, but
/// host-side publication must stay loopback-only unless a future API adds an
/// explicit remote exposure mode with authentication.
const LOCALHOST_BIND_IP: &str = "127.0.0.1";

/// Output captured from a command executed inside the devcontainer.
#[derive(Debug, Clone)]
pub struct ExecOutput {
    /// Process exit code (0 indicates success).
    pub exit_code: i32,
    /// Captured standard output bytes.
    pub stdout: Vec<u8>,
    /// Captured standard error bytes.
    pub stderr: Vec<u8>,
}

/// High-level manager for devcontainer lifecycle operations.
///
/// Translates a [`DevcontainerConfig`] into the runtime primitives provided by
/// [`DockerContainerManager`] and manages the full lifecycle: build, start,
/// exec, file transfer, and cleanup.
///
/// # Cleanup Guarantee
///
/// When the manager is dropped, the associated container is forcibly removed
/// via a synchronous `docker rm -f` (or `podman rm -f`) call. This is
/// best-effort -- if the runtime binary is not available or the container
/// has already been removed, the error is silently ignored.
///
/// # Example
///
/// ```rust,no_run
/// use ah_devcontainer::config::DevcontainerConfig;
/// use ah_devcontainer::manager::DevcontainerManager;
/// use std::path::PathBuf;
///
/// # async fn example() -> anyhow::Result<()> {
/// let config = DevcontainerConfig::from_json(r#"{ "image": "alpine:latest" }"#)?;
/// let mut manager = DevcontainerManager::new(config, PathBuf::from("/workspace"))?;
/// manager.start().await?;
/// let output = manager.exec(&["echo", "hello"]).await?;
/// assert_eq!(output.exit_code, 0);
/// manager.stop().await?;
/// # Ok(())
/// # }
/// ```
pub struct DevcontainerManager {
    /// The underlying container runtime manager (Docker or Podman).
    container_manager: DockerContainerManager,

    /// Parsed devcontainer.json configuration.
    config: DevcontainerConfig,

    /// Identifier of the running container, set after `start()` succeeds.
    container_id: Option<ContainerId>,

    /// Host path to the workspace that will be mounted into the container.
    workspace_path: PathBuf,

    /// Access mode for the implicit `/workspace` mount.
    workspace_mount_mode: WorkspaceMountMode,

    /// Port on the host where the REST access point is exposed.
    ///
    /// This port is always published even if not listed in `forwardPorts`.
    access_point_port: u16,
}

impl std::fmt::Debug for DevcontainerManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DevcontainerManager")
            .field("container_id", &self.container_id)
            .field("workspace_path", &self.workspace_path)
            .field("workspace_mount_mode", &self.workspace_mount_mode)
            .field("access_point_port", &self.access_point_port)
            .finish()
    }
}

impl DevcontainerManager {
    /// Create a new devcontainer manager.
    ///
    /// Auto-detects the container runtime (Docker or Podman) on the host.
    /// The `workspace_path` is the host directory that will be bind-mounted
    /// into the container at `/workspace` as a read-only source by default.
    /// Use [`Self::with_in_place_workspace`] only when the caller intentionally
    /// wants host-write-through behavior on a Linux host.
    ///
    /// # Errors
    ///
    /// Returns an error if neither Docker nor Podman is available on the host.
    pub fn new(config: DevcontainerConfig, workspace_path: PathBuf) -> Result<Self> {
        let container_manager = DockerContainerManager::detect()
            .context("failed to detect container runtime for devcontainer")?;

        info!(
            runtime = ?container_manager.runtime_kind(),
            workspace = %workspace_path.display(),
            "created DevcontainerManager"
        );

        Ok(Self {
            container_manager,
            config,
            container_id: None,
            workspace_path,
            workspace_mount_mode: WorkspaceMountMode::default(),
            access_point_port: DEFAULT_ACCESS_POINT_PORT,
        })
    }

    /// Create a new devcontainer manager with a specific runtime kind.
    ///
    /// Unlike [`new`](Self::new), this does not auto-detect the runtime.
    /// Useful for testing or when the caller knows which runtime to use.
    ///
    /// # Errors
    ///
    /// Returns an error if the specified runtime kind is Incus (not supported
    /// by DockerContainerManager).
    pub fn with_runtime(
        config: DevcontainerConfig,
        workspace_path: PathBuf,
        runtime: RuntimeKind,
    ) -> Result<Self> {
        let container_manager = DockerContainerManager::new(runtime)
            .context("failed to create container manager for devcontainer")?;

        Ok(Self {
            container_manager,
            config,
            container_id: None,
            workspace_path,
            workspace_mount_mode: WorkspaceMountMode::default(),
            access_point_port: DEFAULT_ACCESS_POINT_PORT,
        })
    }

    /// Override the REST access point port (default: 9080).
    ///
    /// Must be called before [`start`](Self::start).
    pub fn with_access_point_port(mut self, port: u16) -> Self {
        self.access_point_port = port;
        self
    }

    /// Configure how the host workspace path is mounted at `/workspace`.
    ///
    /// # Errors
    ///
    /// Returns an error when requesting an in-place read-write bind mount on a
    /// non-Linux host.
    pub fn with_workspace_mount_mode(mut self, mode: WorkspaceMountMode) -> Result<Self> {
        validate_workspace_mount_mode_for_current_os(mode)?;
        self.workspace_mount_mode = mode;
        Ok(self)
    }

    /// Opt into an in-place read-write workspace bind mount.
    ///
    /// This is intended for Linux-only workflows that explicitly want the
    /// container to mutate the host workspace. Agent-managed devcontainers
    /// should normally keep the default read-only source mount and copy into a
    /// container-local workspace before executing build tools.
    ///
    /// # Errors
    ///
    /// Returns an error on macOS and Windows hosts.
    pub fn with_in_place_workspace(self) -> Result<Self> {
        self.with_workspace_mount_mode(WorkspaceMountMode::InPlaceReadWrite)
    }

    /// Returns the configured workspace mount mode.
    pub fn workspace_mount_mode(&self) -> WorkspaceMountMode {
        self.workspace_mount_mode
    }

    /// Start the devcontainer.
    ///
    /// This method:
    /// 1. Builds the image if a `build` section is present in the config
    /// 2. Creates and starts the container with mounts, env, and port forwarding
    /// 3. Runs the `postCreateCommand` if specified
    /// 4. Runs the `postStartCommand` if specified
    ///
    /// After this method returns successfully, the container is running and
    /// ready to accept exec commands.
    ///
    /// # Errors
    ///
    /// Returns an error if the container is already running, if the image
    /// cannot be built/pulled, or if the container fails to start.
    pub async fn start(&mut self) -> Result<()> {
        if self.container_id.is_some() {
            bail!("devcontainer is already running; stop it first");
        }

        // Build the image if a Dockerfile is specified.
        if self.config.effective_dockerfile().is_some() {
            self.build_image().await.context("failed to build devcontainer image")?;
        }

        // Convert the devcontainer config to a container runtime config.
        let container_config = self
            .to_container_config()
            .context("failed to convert devcontainer config to container config")?;

        info!(
            image = %container_config.image.name,
            reference = %container_config.image.reference,
            mounts = container_config.mounts.len(),
            env_vars = container_config.environment.len(),
            ports = container_config.network.published_ports.len(),
            "starting devcontainer"
        );

        // Start the container via the lifecycle trait.
        let container_id = self
            .container_manager
            .start(&container_config)
            .await
            .context("failed to start devcontainer")?;

        info!(container = %container_id.0, "devcontainer started");
        self.container_id = Some(container_id);

        // Run post-create command if specified.
        if self.config.post_create_command.is_some() {
            self.run_lifecycle_command(
                "postCreateCommand",
                &self.config.post_create_command.clone(),
            )
            .await
            .context("postCreateCommand failed")?;
        }

        // Run post-start command if specified.
        if self.config.post_start_command.is_some() {
            self.run_lifecycle_command("postStartCommand", &self.config.post_start_command.clone())
                .await
                .context("postStartCommand failed")?;
        }

        Ok(())
    }

    /// Stop the devcontainer and remove it.
    ///
    /// After this method returns, the container ID is cleared and the manager
    /// can be restarted with [`start`](Self::start).
    ///
    /// # Errors
    ///
    /// Returns an error if no container is running or if the stop operation fails.
    pub async fn stop(&mut self) -> Result<()> {
        let id = self
            .container_id
            .take()
            .ok_or_else(|| anyhow::anyhow!("no devcontainer is running"))?;

        info!(container = %id.0, "stopping devcontainer");

        self.container_manager
            .stop(&id)
            .await
            .with_context(|| format!("failed to stop devcontainer {}", id.0))?;

        info!(container = %id.0, "devcontainer stopped");
        Ok(())
    }

    /// Execute a command inside the running devcontainer.
    ///
    /// Uses `docker exec` (or `podman exec`) asynchronously via
    /// [`tokio::process::Command`].
    ///
    /// # Arguments
    ///
    /// * `cmd` - Command and arguments to execute (e.g. `&["echo", "hello"]`)
    ///
    /// # Errors
    ///
    /// Returns an error if no container is running or if the exec fails to
    /// launch (note: a non-zero exit code is NOT an error -- check
    /// `ExecOutput::exit_code`).
    pub async fn exec(&self, cmd: &[&str]) -> Result<ExecOutput> {
        let id = self
            .container_id
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("no devcontainer is running"))?;

        let bin = self.runtime_binary();
        let command_summary = command_summary_for_diagnostics(cmd);
        debug!(
            container = %id.0,
            command = %command_summary,
            runtime = bin,
            "executing command in devcontainer"
        );

        let mut process = tokio::process::Command::new(bin);
        process.arg("exec").arg(&id.0);
        for arg in cmd {
            process.arg(arg);
        }

        let output = process.output().await.with_context(|| {
            format!(
                "failed to exec `{bin} exec {}` for {}",
                id.0, command_summary
            )
        })?;

        let exec_output = ExecOutput {
            exit_code: output.status.code().unwrap_or(-1),
            stdout: output.stdout,
            stderr: output.stderr,
        };

        debug!(
            container = %id.0,
            exit_code = exec_output.exit_code,
            stdout_len = exec_output.stdout.len(),
            stderr_len = exec_output.stderr.len(),
            "exec completed"
        );

        Ok(exec_output)
    }

    /// Copy a file or directory from the host into the devcontainer.
    ///
    /// Uses `docker cp` (or `podman cp`) asynchronously.
    ///
    /// # Arguments
    ///
    /// * `src` - Source path on the host
    /// * `dst` - Destination path inside the container
    ///
    /// # Errors
    ///
    /// Returns an error if no container is running or if the copy fails.
    pub async fn copy_in(&self, src: &Path, dst: &Path) -> Result<()> {
        let id = self
            .container_id
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("no devcontainer is running"))?;

        let bin = self.runtime_binary();
        debug!(
            container = %id.0,
            src = %src.display(),
            dst = %dst.display(),
            "copying file into devcontainer"
        );

        let output = tokio::process::Command::new(bin)
            .args([
                "cp",
                &src.to_string_lossy(),
                &format!("{}:{}", id.0, dst.display()),
            ])
            .output()
            .await
            .with_context(|| {
                format!(
                    "failed to copy {} into container {}:{}",
                    src.display(),
                    id.0,
                    dst.display()
                )
            })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!(
                "copy_in failed (exit {}): {}",
                output.status.code().unwrap_or(-1),
                stderr.trim()
            );
        }

        debug!(
            container = %id.0,
            src = %src.display(),
            dst = %dst.display(),
            "copy_in completed"
        );
        Ok(())
    }

    /// Copy a file or directory from the devcontainer to the host.
    ///
    /// Uses `docker cp` (or `podman cp`) asynchronously.
    ///
    /// # Arguments
    ///
    /// * `src` - Source path inside the container
    /// * `dst` - Destination path on the host
    ///
    /// # Errors
    ///
    /// Returns an error if no container is running or if the copy fails.
    pub async fn copy_out(&self, src: &Path, dst: &Path) -> Result<()> {
        let id = self
            .container_id
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("no devcontainer is running"))?;

        let bin = self.runtime_binary();
        debug!(
            container = %id.0,
            src = %src.display(),
            dst = %dst.display(),
            "copying file from devcontainer"
        );

        let output = tokio::process::Command::new(bin)
            .args([
                "cp",
                &format!("{}:{}", id.0, src.display()),
                &dst.to_string_lossy(),
            ])
            .output()
            .await
            .with_context(|| {
                format!(
                    "failed to copy {}:{} to {}",
                    id.0,
                    src.display(),
                    dst.display()
                )
            })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!(
                "copy_out failed (exit {}): {}",
                output.status.code().unwrap_or(-1),
                stderr.trim()
            );
        }

        debug!(
            container = %id.0,
            src = %src.display(),
            dst = %dst.display(),
            "copy_out completed"
        );
        Ok(())
    }

    /// Returns the container ID if a container is currently running.
    pub fn container_id(&self) -> Option<&ContainerId> {
        self.container_id.as_ref()
    }

    /// Returns the host port where the REST access point is exposed.
    pub fn access_point_port(&self) -> u16 {
        self.access_point_port
    }

    /// Check whether the devcontainer is currently running.
    ///
    /// Returns the health check result from the underlying runtime.
    ///
    /// # Errors
    ///
    /// Returns an error if no container is running or if the health check fails.
    pub async fn is_running(&self) -> Result<HealthCheck> {
        let id = self
            .container_id
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("no devcontainer is running"))?;

        self.container_manager.is_running(id).await
    }

    /// Convert the [`DevcontainerConfig`] into a [`ContainerConfig`] for the runtime.
    ///
    /// Maps devcontainer.json fields to the container runtime's configuration struct:
    /// - `image` -> `ImageSpec`
    /// - `containerEnv` -> `environment`
    /// - `mounts` -> `MountSpec` list (including the workspace bind mount)
    /// - `forwardPorts` + access_point_port -> `NetworkSpec.published_ports`
    fn to_container_config(&self) -> Result<ContainerConfig> {
        // Determine the image to use.
        let image = self.resolve_image_spec().context("failed to resolve container image")?;

        // Build the mount list: workspace mount + user-defined mounts.
        let workspace_mount = match self.workspace_mount_mode {
            WorkspaceMountMode::ReadOnlySource => {
                MountSpec::read_only(&self.workspace_path, "/workspace")
            }
            WorkspaceMountMode::InPlaceReadWrite => {
                validate_workspace_mount_mode_for_current_os(self.workspace_mount_mode)?;
                MountSpec::read_write(&self.workspace_path, "/workspace")
            }
        };
        let mut mounts = vec![workspace_mount];

        // Add user-defined mounts from the devcontainer config.
        for entry in &self.config.mounts {
            match entry {
                MountEntry::String(s) => {
                    if let Some(mount) = parse_docker_mount_string(s) {
                        mounts.push(mount);
                    } else {
                        warn!(mount_string = %s, "failed to parse Docker mount string; skipping");
                    }
                }
                MountEntry::Object {
                    source,
                    target,
                    mount_type,
                } => {
                    let mode = match mount_type.as_str() {
                        "tmpfs" => MountMode::Tmpfs { size_bytes: None },
                        _ => MountMode::ReadWrite,
                    };
                    mounts.push(MountSpec {
                        source: PathBuf::from(source),
                        target: PathBuf::from(target),
                        mode,
                        uid_gid: None,
                    });
                }
            }
        }

        // Build the published ports list.
        let mut published_ports: Vec<PortMap> = Vec::new();

        // Always publish the REST access point port.
        published_ports.push(PortMap {
            host_ip: Some(LOCALHOST_BIND_IP.to_string()),
            host: self.access_point_port,
            container: DEFAULT_ACCESS_POINT_PORT,
            protocol: "tcp".to_string(),
        });

        // Add user-defined forwarded ports (1:1 host:container mapping).
        for &port in &self.config.forward_ports {
            // Skip if this port is already published as the access point.
            if port == DEFAULT_ACCESS_POINT_PORT {
                continue;
            }
            published_ports.push(PortMap {
                host_ip: Some(LOCALHOST_BIND_IP.to_string()),
                host: port,
                container: port,
                protocol: "tcp".to_string(),
            });
        }

        // Build the environment variables map.
        let environment: HashMap<String, String> = self.config.container_env.clone();

        // Generate a unique container name.
        let name = format!("ah-devcontainer-{}", uuid::Uuid::new_v4());

        let runtime = self.container_manager.runtime_kind();

        Ok(ContainerConfig {
            image,
            mounts,
            network: NetworkSpec {
                name: "bridge".to_string(),
                subnet_cidr: None,
                dns: vec![],
                allow_egress: true,
                published_ports,
            },
            environment,
            limits: ResourceLimits::default(),
            user: None,
            name: Some(name),
            runtime,
        })
    }

    /// Resolve the image specification from the devcontainer config.
    ///
    /// If a build section with a dockerfile is present, uses a generated image
    /// name (the image will be built by [`build_image`](Self::build_image)).
    /// Otherwise uses the `image` field directly.
    fn resolve_image_spec(&self) -> Result<ImageSpec> {
        if let Some(dockerfile) = self.config.effective_dockerfile() {
            // When building from a Dockerfile, use a generated image name.
            // The build context is resolved relative to the workspace path.
            let context_rel = self.config.effective_build_context().unwrap_or(".");
            let build_context = self.workspace_path.join(context_rel);
            let image_tag = format!("ah-devcontainer-{}", uuid::Uuid::new_v4());

            debug!(
                dockerfile = %dockerfile,
                context = %build_context.display(),
                tag = %image_tag,
                "resolved image from build config"
            );

            Ok(ImageSpec {
                name: image_tag,
                reference: "latest".to_string(),
                build_context: Some(build_context),
                import_path: None,
            })
        } else if let Some(image_str) = &self.config.image {
            // Parse "name:tag" format, defaulting tag to "latest".
            let (name, reference) = parse_image_reference(image_str);

            debug!(
                name = %name,
                reference = %reference,
                "resolved image from config"
            );

            Ok(ImageSpec {
                name: name.to_string(),
                reference: reference.to_string(),
                build_context: None,
                import_path: None,
            })
        } else {
            bail!("devcontainer.json must specify either 'image' or 'build.dockerfile'")
        }
    }

    /// Build the devcontainer image from the Dockerfile specified in the config.
    ///
    /// Uses `docker build` (or `podman build`) with the build context and args
    /// from the devcontainer config. The built image is tagged with a generated
    /// name that will be used by [`to_container_config`](Self::to_container_config).
    async fn build_image(&self) -> Result<()> {
        let dockerfile = self
            .config
            .effective_dockerfile()
            .ok_or_else(|| anyhow::anyhow!("no dockerfile in devcontainer config"))?;

        let context_rel = self.config.effective_build_context().unwrap_or(".");
        let build_context = self.workspace_path.join(context_rel);
        let dockerfile_path = build_context.join(dockerfile);

        let image_tag = format!("ah-devcontainer-build:{}", uuid::Uuid::new_v4());

        info!(
            dockerfile = %dockerfile_path.display(),
            context = %build_context.display(),
            tag = %image_tag,
            "building devcontainer image"
        );

        let bin = self.runtime_binary();
        let mut cmd = tokio::process::Command::new(bin);
        cmd.arg("build").arg("-f").arg(&dockerfile_path).arg("-t").arg(&image_tag);

        // Add build args from the config.
        if let Some(build) = &self.config.build {
            for (key, value) in &build.args {
                cmd.arg("--build-arg").arg(format!("{key}={value}"));
            }
        }

        cmd.arg(&build_context);

        let output =
            cmd.output().await.with_context(|| format!("failed to execute `{bin} build`"))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!(
                "image build failed (exit {}): {}",
                output.status.code().unwrap_or(-1),
                stderr.trim()
            );
        }

        info!(tag = %image_tag, "devcontainer image built successfully");
        Ok(())
    }

    /// Run a lifecycle command (postCreateCommand or postStartCommand) inside
    /// the container.
    ///
    /// Single-string commands are executed via `sh -c` to allow shell features
    /// (pipes, redirects, etc.). Array commands are executed directly.
    async fn run_lifecycle_command(
        &self,
        label: &str,
        command: &Option<CommandSpec>,
    ) -> Result<()> {
        let cmd = match command {
            Some(c) => c,
            None => return Ok(()),
        };

        info!(label = %label, "running lifecycle command");

        let output = match cmd {
            CommandSpec::Single(s) => self.exec(&["sh", "-c", s]).await?,
            CommandSpec::Array(parts) => {
                let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
                self.exec(&refs).await?
            }
        };

        if output.exit_code != 0 {
            let stderr = String::from_utf8_lossy(&output.stderr);
            warn!(
                label = %label,
                exit_code = output.exit_code,
                stderr = %stderr.trim(),
                "lifecycle command returned non-zero exit code"
            );
        } else {
            info!(label = %label, "lifecycle command completed successfully");
        }

        Ok(())
    }

    /// Returns the binary name for the active container runtime.
    fn runtime_binary(&self) -> &'static str {
        runtime_binary_for(self.container_manager.runtime_kind())
    }

    /// Set the container ID directly, bypassing `start()`.
    ///
    /// This is intended for integration tests that start the container via CLI
    /// (to include a custom command like `sleep infinity`) and then test the
    /// manager's exec/copy/stop methods. Not exposed in the public API --
    /// only accessible within the crate and its tests.
    ///
    /// # Why this exists
    ///
    /// The [`ContainerConfig`] from `ah-container-runtime` does not expose a
    /// `command` field, so `start()` with alpine will cause the container to
    /// exit immediately (alpine's default CMD is `/bin/sh` which exits in
    /// detached mode). Integration tests work around this by starting the
    /// container manually with `sleep infinity` and injecting the container ID.
    #[doc(hidden)]
    pub fn set_container_id_for_testing(&mut self, id: ContainerId) {
        self.container_id = Some(id);
    }

    /// Clear the container ID without stopping the container.
    ///
    /// Used in integration tests to prevent the `Drop` handler from removing a
    /// container that is managed by a separate cleanup guard.
    #[doc(hidden)]
    pub fn clear_container_id_for_testing(&mut self) {
        self.container_id = None;
    }
}

/// Drop handler that performs best-effort container cleanup.
///
/// When the [`DevcontainerManager`] is dropped (either normally or during a
/// panic), this handler forcibly removes the container to prevent resource
/// leaks. The cleanup is synchronous since `Drop` cannot be async.
///
/// If the cleanup fails (e.g. the runtime binary is not available, or the
/// container was already removed), the error is silently ignored.
impl Drop for DevcontainerManager {
    fn drop(&mut self) {
        if let Some(id) = &self.container_id {
            let bin = self.runtime_binary();
            info!(container = %id.0, runtime = bin, "cleaning up devcontainer on drop");

            // Best-effort synchronous removal. We use `rm -f` which combines
            // stop + remove and does not error if the container is already gone.
            let result = std::process::Command::new(bin)
                .args(["rm", "-f", &id.0])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();

            match result {
                Ok(status) if status.success() => {
                    debug!(container = %id.0, "devcontainer removed during drop");
                }
                Ok(status) => {
                    warn!(
                        container = %id.0,
                        exit_code = status.code(),
                        "failed to remove devcontainer during drop"
                    );
                }
                Err(e) => {
                    warn!(
                        container = %id.0,
                        error = %e,
                        "failed to run cleanup command during drop"
                    );
                }
            }
        }
    }
}

/// Map a [`RuntimeKind`] to the CLI binary name.
///
/// This is a local equivalent of `ah_container_runtime::binary_for` which is
/// crate-private in the runtime crate.
fn runtime_binary_for(kind: RuntimeKind) -> &'static str {
    match kind {
        RuntimeKind::Docker => "docker",
        RuntimeKind::Podman => "podman",
        RuntimeKind::Incus => "incus",
    }
}

fn validate_workspace_mount_mode_for_current_os(mode: WorkspaceMountMode) -> Result<()> {
    validate_workspace_mount_mode_for_os(mode, std::env::consts::OS)
}

fn validate_workspace_mount_mode_for_os(mode: WorkspaceMountMode, os: &str) -> Result<()> {
    if mode == WorkspaceMountMode::InPlaceReadWrite && os != "linux" {
        bail!(
            "in-place read-write devcontainer workspaces are only supported on Linux hosts; \
             refusing to mount the host workspace read-write on {os}"
        );
    }
    Ok(())
}

/// Parse a Docker mount string into a [`MountSpec`].
///
/// Docker mount strings use comma-separated key=value pairs:
/// `"type=bind,source=/host/path,target=/container/path,readonly"`
///
/// Supported keys:
/// - `type`: mount type (bind, volume, tmpfs) -- defaults to "bind"
/// - `source` / `src`: host path or volume name
/// - `target` / `dst` / `destination`: container path
/// - `readonly` / `ro`: sets read-only mode (presence alone, no value needed)
///
/// See <https://docs.docker.com/engine/storage/bind-mounts/#choose-the--v-or---mount-flag>
fn parse_docker_mount_string(s: &str) -> Option<MountSpec> {
    let mut mount_type = "bind";
    let mut source: Option<&str> = None;
    let mut target: Option<&str> = None;
    let mut readonly = false;

    for part in s.split(',') {
        let part = part.trim();
        if let Some((key, value)) = part.split_once('=') {
            match key {
                "type" => mount_type = value,
                "source" | "src" => source = Some(value),
                "target" | "dst" | "destination" => target = Some(value),
                _ => {
                    // Ignore unknown keys for forward compatibility.
                    debug!(key = %key, value = %value, "ignoring unknown mount key");
                }
            }
        } else {
            // Handle boolean flags like "readonly" or "ro".
            match part {
                "readonly" | "ro" => readonly = true,
                "" => {} // Skip empty parts.
                _ => {
                    debug!(flag = %part, "ignoring unknown mount flag");
                }
            }
        }
    }

    let target_path = PathBuf::from(target?);

    let mode = if mount_type == "tmpfs" {
        MountMode::Tmpfs { size_bytes: None }
    } else if readonly {
        MountMode::ReadOnly
    } else {
        MountMode::ReadWrite
    };

    // For tmpfs mounts, source is optional; use an empty path.
    let source_path = PathBuf::from(source.unwrap_or(""));

    Some(MountSpec {
        source: source_path,
        target: target_path,
        mode,
        uid_gid: None,
    })
}

/// Parse an image reference string into (name, tag) components.
///
/// Handles the following formats:
/// - `"alpine"` -> `("alpine", "latest")`
/// - `"alpine:3.18"` -> `("alpine", "3.18")`
/// - `"registry.example.com/org/image:v1.0"` -> `("registry.example.com/org/image", "v1.0")`
/// - `"image@sha256:abc..."` -> `("image", "sha256:abc...")`
fn parse_image_reference(image: &str) -> (&str, &str) {
    // Check for digest reference first (image@sha256:...).
    if let Some((name, digest)) = image.split_once('@') {
        return (name, digest);
    }

    // Split on the last colon, but be careful about registry prefixes
    // that contain colons for port numbers (e.g. "registry:5000/image:tag").
    // The tag is the part after the last colon that doesn't contain a slash.
    if let Some(colon_pos) = image.rfind(':') {
        let after_colon = &image[colon_pos + 1..];
        // If the part after the colon contains a slash, it's a registry port,
        // not a tag (e.g. "localhost:5000/image").
        if !after_colon.contains('/') {
            return (&image[..colon_pos], after_colon);
        }
    }

    // No tag or digest -- default to "latest".
    (image, "latest")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_image_reference() {
        assert_eq!(parse_image_reference("alpine"), ("alpine", "latest"));
        assert_eq!(parse_image_reference("alpine:3.18"), ("alpine", "3.18"));
        assert_eq!(
            parse_image_reference("registry.example.com/org/image:v1.0"),
            ("registry.example.com/org/image", "v1.0")
        );
        assert_eq!(
            parse_image_reference("image@sha256:abcdef1234567890"),
            ("image", "sha256:abcdef1234567890")
        );
        // Registry with port but no tag.
        assert_eq!(
            parse_image_reference("localhost:5000/myimage"),
            ("localhost:5000/myimage", "latest")
        );
        // Registry with port and tag.
        assert_eq!(
            parse_image_reference("localhost:5000/myimage:v2"),
            ("localhost:5000/myimage", "v2")
        );
    }

    #[test]
    fn test_parse_docker_mount_string_bind() {
        let spec = parse_docker_mount_string("type=bind,source=/host/data,target=/data")
            .expect("should parse bind mount");
        assert_eq!(spec.source, PathBuf::from("/host/data"));
        assert_eq!(spec.target, PathBuf::from("/data"));
        assert_eq!(spec.mode, MountMode::ReadWrite);
    }

    #[test]
    fn test_parse_docker_mount_string_readonly() {
        let spec = parse_docker_mount_string("type=bind,source=/host/data,target=/data,readonly")
            .expect("should parse readonly mount");
        assert_eq!(spec.mode, MountMode::ReadOnly);
    }

    #[test]
    fn test_parse_docker_mount_string_tmpfs() {
        let spec =
            parse_docker_mount_string("type=tmpfs,target=/tmp").expect("should parse tmpfs mount");
        assert_eq!(spec.target, PathBuf::from("/tmp"));
        assert!(matches!(spec.mode, MountMode::Tmpfs { .. }));
    }

    #[test]
    fn test_parse_docker_mount_string_src_dst_aliases() {
        let spec = parse_docker_mount_string("type=bind,src=/a,dst=/b")
            .expect("should parse with aliases");
        assert_eq!(spec.source, PathBuf::from("/a"));
        assert_eq!(spec.target, PathBuf::from("/b"));
    }

    #[test]
    fn test_parse_docker_mount_string_missing_target() {
        // Missing target should return None.
        assert!(parse_docker_mount_string("type=bind,source=/host").is_none());
    }

    #[test]
    fn default_workspace_mount_is_read_only() {
        let config = DevcontainerConfig::from_json(r#"{ "image": "alpine:latest" }"#)
            .expect("minimal devcontainer config parses");
        let manager = DevcontainerManager::with_runtime(
            config,
            PathBuf::from("/host/source"),
            RuntimeKind::Docker,
        )
        .expect("test manager should not probe docker");

        let container_config =
            manager.to_container_config().expect("container config should render");
        let workspace_mount = container_config
            .mounts
            .iter()
            .find(|mount| mount.target.as_path() == Path::new("/workspace"))
            .expect("implicit workspace mount should exist");

        assert_eq!(workspace_mount.source, PathBuf::from("/host/source"));
        assert_eq!(workspace_mount.mode, MountMode::ReadOnly);
    }

    #[test]
    fn explicit_in_place_workspace_mount_is_read_write_on_linux() {
        let config = DevcontainerConfig::from_json(r#"{ "image": "alpine:latest" }"#)
            .expect("minimal devcontainer config parses");
        let manager = DevcontainerManager::with_runtime(
            config,
            PathBuf::from("/host/workspace"),
            RuntimeKind::Docker,
        )
        .expect("test manager should not probe docker")
        .with_workspace_mount_mode(WorkspaceMountMode::InPlaceReadWrite);

        if std::env::consts::OS == "linux" {
            let container_config = manager
                .expect("Linux hosts may opt into in-place devcontainer workspaces")
                .to_container_config()
                .expect("container config should render");
            let workspace_mount = container_config
                .mounts
                .iter()
                .find(|mount| mount.target.as_path() == Path::new("/workspace"))
                .expect("implicit workspace mount should exist");

            assert_eq!(workspace_mount.mode, MountMode::ReadWrite);
        } else {
            let error = manager.expect_err("non-Linux hosts must reject in-place workspace mode");
            assert!(
                error.to_string().contains("only supported on Linux hosts"),
                "unexpected error: {error}"
            );
        }
    }

    #[test]
    fn in_place_workspace_mode_is_rejected_for_macos_and_windows() {
        for os in ["macos", "windows"] {
            let error =
                validate_workspace_mount_mode_for_os(WorkspaceMountMode::InPlaceReadWrite, os)
                    .expect_err("non-Linux hosts must reject in-place workspaces");
            assert!(
                error.to_string().contains("only supported on Linux hosts"),
                "unexpected error for {os}: {error}"
            );
        }

        validate_workspace_mount_mode_for_os(WorkspaceMountMode::InPlaceReadWrite, "linux")
            .expect("Linux hosts may explicitly opt into in-place workspaces");
        validate_workspace_mount_mode_for_os(WorkspaceMountMode::ReadOnlySource, "macos")
            .expect("read-only source mounts are portable");
        validate_workspace_mount_mode_for_os(WorkspaceMountMode::ReadOnlySource, "windows")
            .expect("read-only source mounts are portable");
    }

    #[test]
    fn devcontainer_published_ports_bind_to_loopback_only() {
        let config = DevcontainerConfig::from_json(
            r#"{ "image": "alpine:latest", "forwardPorts": [8080] }"#,
        )
        .expect("config should parse");
        let manager = DevcontainerManager::with_runtime(
            config,
            PathBuf::from("/workspace"),
            RuntimeKind::Docker,
        )
        .expect("manager should construct");

        let container_config =
            manager.to_container_config().expect("container config should be generated");
        let ports = &container_config.network.published_ports;

        assert_eq!(
            ports.len(),
            2,
            "REST access point plus requested forwardPort"
        );
        for port in ports {
            assert_eq!(
                port.host_ip.as_deref(),
                Some("127.0.0.1"),
                "published port {}->{} must not listen on all host interfaces",
                port.host,
                port.container
            );
        }
    }
}
