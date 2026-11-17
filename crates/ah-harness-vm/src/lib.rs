// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! VM lifecycle management for multi-OS testing.
//!
//! This crate provides programmatic control over QEMU virtual machines for testing
//! purposes. It manages the full lifecycle of VMs including:
//! - Building VM images via Nix
//! - Starting VMs with proper configuration
//! - Waiting for SSH availability
//! - Stopping VMs cleanly without orphan processes
//!
//! # Supported Operating Systems
//!
//! - **Linux (Ubuntu)**: Uses SSH key authentication and Nix-built VM packages.
//!   See [`VMConfig`] and [`VMInstance`] for the primary API.
//!
//! - **macOS (Darwin)**: Uses password authentication (sshpass) with pre-built
//!   OpenCore-based VMs. See the [`darwin`] module for the Darwin-specific API.
//!
//! - **Windows**: Uses password authentication (sshpass) with pre-built Windows
//!   VMs using VirtIO drivers. See the [`windows`] module for the Windows-specific API.
//!
//! # Architecture
//!
//! The VM lifecycle is managed through platform-specific instance types:
//!
//! - [`VMInstance`]: For Linux VMs (Ubuntu) with SSH key authentication
//! - [`darwin::DarwinVMInstance`]: For macOS VMs with password authentication
//! - [`windows::WindowsVMInstance`]: For Windows VMs with VirtIO drivers
//!
//! Both share common traits:
//! - Configuration structs
//! - Process management (QEMU process)
//! - SSH connectivity checks
//! - Clean shutdown with process verification
//!
//! # Example: Ubuntu VM
//!
//! ```no_run
//! use ah_harness_vm::{VMConfig, VMInstance};
//! use std::path::PathBuf;
//! use std::time::Duration;
//!
//! # tokio_test::block_on(async {
//! let config = VMConfig {
//!     name: "test-vm".to_string(),
//!     vm_package: "ubuntu-2404-vm".to_string(),
//!     ssh_port: 2224,
//!     ssh_username: "agent".to_string(),
//!     ssh_key_path: PathBuf::from("./result/ssh-key/id_ed25519"),
//! };
//!
//! let mut vm = VMInstance::new(config).expect("Failed to create VM");
//! vm.start().await.expect("Failed to start VM");
//! vm.wait_for_ssh(Duration::from_secs(120)).await.expect("Failed to connect via SSH");
//! vm.stop().await.expect("Failed to stop VM");
//! # });
//! ```
//!
//! # Example: macOS VM
//!
//! ```no_run
//! use ah_harness_vm::darwin::{DarwinVMConfig, DarwinVMInstance};
//! use std::path::PathBuf;
//! use std::time::Duration;
//!
//! # tokio_test::block_on(async {
//! let config = DarwinVMConfig::new("test-macos", "/path/to/macos-vm")
//!     .with_ssh_port(2225)
//!     .with_credentials("admin", "admin");
//!
//! let mut vm = DarwinVMInstance::new(config).expect("Failed to create VM");
//! vm.start().await.expect("Failed to start VM");
//! // macOS needs longer boot time
//! vm.wait_for_ssh(Duration::from_secs(180)).await.expect("Failed to connect via SSH");
//! let health = vm.health_check(Duration::from_secs(30)).await.expect("Health check failed");
//! println!("Running: {}", health);
//! vm.stop().await.expect("Failed to stop VM");
//! # });
//! ```
//!
//! # Example: Windows VM
//!
//! ```no_run
//! use ah_harness_vm::windows::{WindowsVMConfig, WindowsVMInstance};
//! use std::path::PathBuf;
//! use std::time::Duration;
//!
//! # tokio_test::block_on(async {
//! let config = WindowsVMConfig::new("test-windows", "/path/to/windows-vm")
//!     .with_ssh_port(2223)
//!     .with_credentials("admin", "admin");
//!
//! let mut vm = WindowsVMInstance::new(config).expect("Failed to create VM");
//! vm.start().await.expect("Failed to start VM");
//! // Windows needs longer boot time
//! vm.wait_for_ssh(Duration::from_secs(300)).await.expect("Failed to connect via SSH");
//!
//! // Verify VirtIO drivers are loaded
//! let drivers = vm.verify_virtio_drivers(Duration::from_secs(60)).await.expect("Driver check failed");
//! println!("VirtIO drivers: {}", drivers.summary);
//!
//! let health = vm.health_check(Duration::from_secs(30)).await.expect("Health check failed");
//! println!("Running: {}", health);
//! vm.stop().await.expect("Failed to stop VM");
//! # });
//! ```
//!
//! # Safety and Resource Management
//!
//! The implementation follows defensive programming practices:
//! - VMs are automatically stopped when instances are dropped
//! - Process cleanup is verified to prevent orphan QEMU processes
//! - SSH credentials are handled appropriately for each platform
//! - All errors are properly propagated with context
//!
//! # References
//!
//! - QEMU documentation: <https://www.qemu.org/docs/master/>
//! - Cloud-init: <https://cloudinit.readthedocs.io/>
//! - SSH protocol: <https://www.openssh.com/specs.html>
//! - Nix flakes: <https://nixos.org/manual/nix/stable/command-ref/new-cli/nix3-flake.html>
//! - OpenCore: <https://github.com/acidanthera/OpenCorePkg>
//! - OSX-KVM: <https://github.com/kholia/OSX-KVM>

#![deny(unsafe_code)]
#![deny(missing_docs)]

use ah_process_output::ReliableOutput;
#[cfg(not(windows))]
pub mod darwin;
pub mod test_isolation;
pub mod windows;

// Re-export EnrollmentRecord for convenience in tests
pub use ah_followerd::EnrollmentRecord;

pub use ah_source_snapshot::{
    IsolatedGitSnapshot, IsolatedGitSnapshotStats, SnapshotRepositoryStats,
    build_isolated_git_snapshot,
};

// Re-export the test-isolation surface for the `ah-harness-vm` binary
// + downstream `just test-in-vm` consumers (M35 + M36).
pub use test_isolation::{
    HostFsExposure, ResourceCaps, TestIsolationConfig, TestIsolationError, TestIsolationOutcome,
    TestIsolationPlan, TestIsolationStage, TestRunSummary, VmLifecycleHooks,
};

use anyhow::{Context, Result};
use std::net::TcpListener;
#[cfg(target_os = "linux")]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use thiserror::Error;
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};
use tracing::{debug, info, warn};

const QEMU_START_PORT_RETRY_ATTEMPTS: usize = 5;
const QEMU_STARTUP_TIMEOUT: Duration = Duration::from_secs(180);
const QEMU_STARTUP_STABILITY_GRACE: Duration = Duration::from_millis(500);
const QEMU_STDERR_TAIL_LIMIT: usize = 64 * 1024;
const QEMU_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);
const QEMU_FORCE_KILL_TIMEOUT: Duration = Duration::from_secs(5);
const QEMU_DROP_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);
const QEMU_DROP_POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Escape a string for safe use in shell commands.
///
/// This wraps the string in single quotes and escapes any embedded single quotes.
/// This prevents shell injection vulnerabilities when building commands.
///
/// # Examples
///
/// ```
/// # use ah_harness_vm::shell_escape;
/// assert_eq!(shell_escape("hello"), "'hello'");
/// assert_eq!(shell_escape("it's"), "'it'\\''s'");
/// ```
pub fn shell_escape(s: &str) -> String {
    // Replace ' with '\'' (close quote, escaped single quote, open quote).
    // Then wrap the whole thing in single quotes.
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Errors that can occur during VM lifecycle operations.
#[derive(Debug, Error)]
pub enum VMError {
    /// Failed to build the VM package using Nix.
    #[error("VM build failed: {0}")]
    BuildFailed(String),

    /// Failed to start the VM process.
    #[error("VM start failed: {0}")]
    StartFailed(String),

    /// Failed to construct the sparse, per-run writable VM layer.
    #[error("VM runtime disk preparation failed: {0}")]
    RuntimeDiskPreparationFailed(String),

    /// Timeout waiting for SSH to become available.
    #[error("SSH connection timeout after {0:?}")]
    SSHTimeout(Duration),

    /// Failed to stop the VM cleanly.
    #[error("VM stop failed: {0}")]
    StopFailed(String),

    /// Attempted operation on a VM that is not running.
    #[error("VM process is not running")]
    ProcessNotRunning,

    /// I/O error occurred during VM operations.
    #[error("I/O error: {0}")]
    IoError(#[from] std::io::Error),

    /// Command execution failed with non-zero exit code.
    #[error("Command failed with exit code {exit_code}: {stderr}")]
    CommandFailed {
        /// The exit code returned by the command.
        exit_code: i32,
        /// Standard error output from the command.
        stderr: String,
    },

    /// Command execution timed out.
    #[error("Command timed out after {0:?}")]
    CommandTimeout(Duration),

    /// Generic error with context.
    #[error("VM operation failed: {0}")]
    Other(#[from] anyhow::Error),
}

/// Configuration for a VM instance.
///
/// This struct contains all the parameters needed to create and manage a VM.
#[derive(Debug, Clone)]
pub struct VMConfig {
    /// Unique name for this VM instance (used for logging and identification).
    pub name: String,

    /// Nix flake package name for the VM (e.g., "ubuntu-2404-vm").
    /// This is passed to `nix build .#{vm_package}`.
    pub vm_package: String,

    /// SSH port on the host that forwards to port 22 in the guest.
    ///
    /// This is passed to the VM run script via the `AH_VM_SSH_PORT` environment
    /// variable, allowing tests to avoid port collisions. The default for the
    /// Ubuntu recipes is 2224 when the environment override is not set.
    pub ssh_port: u16,

    /// Username for SSH connections (typically "agent" for our VMs).
    pub ssh_username: String,

    /// Path to the SSH private key for authentication.
    /// The VM's authorized_keys must contain the corresponding public key.
    pub ssh_key_path: PathBuf,
}

/// A managed VM instance.
///
/// This struct represents a running (or startable) VM and provides methods for
/// lifecycle management. The VM is automatically stopped when this instance is
/// dropped, ensuring no orphan processes remain.
///
/// # Process Management
///
/// The implementation tracks the QEMU process and ensures proper cleanup:
/// - QEMU remains a foreground child of the harness
/// - Linux configures a kernel parent-death signal for abrupt harness exits
/// - The owned child handle remains the authority for shutdown and reaping
/// - Orphan detection verifies no QEMU processes remain after stop
pub struct VMInstance {
    /// Configuration for this VM instance.
    config: VMConfig,

    /// Path to the Nix build result (typically "./result" symlink).
    vm_result_path: PathBuf,

    /// The QEMU process handle, if the VM is running.
    /// This is set by `start()` and cleared by `stop()`.
    process: Option<Child>,

    /// Cached PID of the foreground QEMU process for status and diagnostics.
    ///
    /// Process ownership and force termination always use `process`.
    qemu_pid: Option<i32>,

    /// Task draining QEMU stderr so the guest cannot block on a full pipe.
    stderr_task: Option<JoinHandle<()>>,

    /// Owned per-run VM tree. Dropping it removes the sparse overlay, copied
    /// launcher, seed, and SSH keys after QEMU has been reaped.
    runtime_dir: Option<tempfile::TempDir>,
}

impl VMInstance {
    /// Create a new VM instance with the given configuration.
    ///
    /// This method performs a Nix build of the VM package to ensure the VM image
    /// is available. The build result is stored as a symlink at `./result-{name}`.
    ///
    /// # Arguments
    ///
    /// * `config` - VM configuration including package name and SSH settings
    ///
    /// # Errors
    ///
    /// Returns `VMError::BuildFailed` if the Nix build fails.
    ///
    /// # Example
    ///
    /// ```no_run
    /// use ah_harness_vm::{VMConfig, VMInstance};
    /// use std::path::PathBuf;
    ///
    /// let config = VMConfig {
    ///     name: "test-vm".to_string(),
    ///     vm_package: "ubuntu-2404-vm".to_string(),
    ///     ssh_port: 2224,
    ///     ssh_username: "agent".to_string(),
    ///     ssh_key_path: PathBuf::from("./result/ssh-key/id_ed25519"),
    /// };
    ///
    /// let vm = VMInstance::new(config).expect("Failed to create VM");
    /// ```
    pub fn new(config: VMConfig) -> Result<Self, VMError> {
        info!("Creating VM instance: {}", config.name);

        // Build the VM package using Nix.
        // We use a unique result symlink per VM to avoid conflicts with parallel tests.
        // The --no-link option would avoid creating the symlink, but we need it to
        // find the run-vm script later.
        let result_link = format!("result-{}", config.name);
        let build_output = std::process::Command::new("nix")
            .args([
                "build",
                &format!(".#{}", config.vm_package),
                "-o",
                &result_link,
            ])
            .reliable_output()
            .context("Failed to execute nix build command")?;

        // Check if the build succeeded.
        // Nix build failures are usually due to:
        // - Package doesn't exist in flake.nix
        // - Build errors in the VM recipe
        // - Missing dependencies or network issues
        if !build_output.status.success() {
            let stderr = String::from_utf8_lossy(&build_output.stderr);
            return Err(VMError::BuildFailed(format!(
                "nix build .#{} failed: {}",
                config.vm_package, stderr
            )));
        }

        info!("VM package built successfully: {}", result_link);

        Ok(Self {
            config,
            vm_result_path: PathBuf::from(result_link),
            process: None,
            qemu_pid: None,
            stderr_task: None,
            runtime_dir: None,
        })
    }

    /// Build a VM package and create an owned sparse disk overlay for one run.
    ///
    /// Unlike [`Self::new`], this constructor never leaves a `result-*`
    /// symlink in the workspace. The package remains immutable in the Nix
    /// store, while a temporary runtime tree contains a qcow2 overlay with the
    /// requested virtual size. The tree is removed automatically after QEMU is
    /// reaped, including preparation-error and cancellation paths.
    pub fn new_ephemeral(
        mut config: VMConfig,
        runtime_root: &Path,
        disk_gib: u32,
    ) -> Result<Self, VMError> {
        info!(
            vm = %config.name,
            disk_gib,
            runtime_root = %runtime_root.display(),
            "creating ephemeral VM instance"
        );

        let runtime_dir = create_ephemeral_runtime_dir(runtime_root, &config.name)?;
        let package_link = runtime_dir.path().join("base-package");
        let package_path = build_vm_package_at_link(&config.vm_package, &package_link)?;
        populate_ephemeral_vm_tree(
            runtime_dir.path(),
            &package_path,
            disk_gib,
            Path::new("qemu-img"),
        )?;
        let vm_result_path = runtime_dir.path().to_path_buf();
        config.ssh_key_path = vm_result_path.join("ssh-key/id_ed25519");

        Ok(Self {
            config,
            vm_result_path,
            process: None,
            qemu_pid: None,
            stderr_task: None,
            runtime_dir: Some(runtime_dir),
        })
    }

    /// Start the VM.
    ///
    /// This method launches the QEMU process using the run-vm script from the Nix
    /// build result. QEMU remains in the foreground so the harness retains a real
    /// child handle for its entire lifetime.
    ///
    /// # Process Management
    ///
    /// On Linux, QEMU configures `PR_SET_PDEATHSIG` before `exec`. A parent-PID
    /// check closes the race where the harness could exit before the signal is
    /// installed. The generated run script uses `exec`, so the setting remains
    /// active on the final QEMU process without requiring an external wrapper.
    ///
    /// # Errors
    ///
    /// Returns `VMError::StartFailed` if:
    /// - The run-vm script is not found
    /// - QEMU fails to start
    /// - QEMU exits or fails to claim the forwarded SSH port during startup
    ///
    /// # Example
    ///
    /// ```no_run
    /// # use ah_harness_vm::{VMConfig, VMInstance};
    /// # use std::path::PathBuf;
    /// # tokio_test::block_on(async {
    /// # let config = VMConfig {
    /// #     name: "test".to_string(),
    /// #     vm_package: "ubuntu-2404-vm".to_string(),
    /// #     ssh_port: 2224,
    /// #     ssh_username: "agent".to_string(),
    /// #     ssh_key_path: PathBuf::from("./result/ssh-key/id_ed25519"),
    /// # };
    /// let mut vm = VMInstance::new(config).unwrap();
    /// vm.start().await.expect("Failed to start VM");
    /// # });
    /// ```
    pub async fn start(&mut self) -> Result<(), VMError> {
        info!("Starting VM: {}", self.config.name);

        // Check if VM is already running.
        if self.process.is_some() {
            warn!("VM {} is already running", self.config.name);
            return Ok(());
        }

        // Construct the path to the run-vm script.
        // The Nix build creates a result directory with bin/run-vm script.
        let run_vm_script = self.vm_result_path.join("bin/run-vm");
        if !run_vm_script.exists() {
            return Err(VMError::StartFailed(format!(
                "run-vm script not found at {}",
                run_vm_script.display()
            )));
        }

        let mut last_port_conflict: Option<VMError> = None;
        for attempt in 1..=QEMU_START_PORT_RETRY_ATTEMPTS {
            match self.start_with_script(&run_vm_script).await {
                Ok(()) => return Ok(()),
                Err(VMError::StartFailed(message)) => {
                    if qemu_start_failed_due_to_hostfwd_port_conflict(&message)
                        && attempt < QEMU_START_PORT_RETRY_ATTEMPTS
                    {
                        warn!(
                            "QEMU could not bind SSH forwarding port {} on attempt {}/{}; retrying with a new port",
                            self.config.ssh_port, attempt, QEMU_START_PORT_RETRY_ATTEMPTS
                        );
                        last_port_conflict = Some(VMError::StartFailed(message));
                        self.config.ssh_port = pick_available_host_forward_port()?;
                    } else {
                        return Err(VMError::StartFailed(message));
                    }
                }
                Err(err) => return Err(err),
            }
        }

        Err(last_port_conflict
            .unwrap_or_else(|| VMError::StartFailed("QEMU start retry loop exhausted".to_string())))
    }

    async fn start_with_script(&mut self, run_vm_script: &Path) -> Result<(), VMError> {
        if !host_forward_port_available(self.config.ssh_port)? {
            return Err(qemu_host_forward_conflict(self.config.ssh_port));
        }

        let mut command = qemu_launch_command(run_vm_script);
        command
            .env("AH_VM_SSH_PORT", self.config.ssh_port.to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(runtime_dir) = &self.runtime_dir {
            // QEMU's `-snapshot` layer is allocated below TMPDIR. Keeping it
            // beside the owned explicit overlay makes host-capacity checks
            // authoritative and lets TempDir reclaim every storage artifact.
            command.env("TMPDIR", runtime_dir.path().join("qemu-tmp"));
        }

        let mut child = command.spawn().map_err(|err| {
            VMError::StartFailed(format!(
                "Failed to spawn QEMU foreground process via {}: {err}",
                run_vm_script.display()
            ))
        })?;
        let qemu_pid = child.id().ok_or_else(|| {
            VMError::StartFailed("Failed to get foreground QEMU process ID".to_string())
        })? as i32;
        let stderr = Arc::new(Mutex::new(Vec::new()));
        let stderr_task = child
            .stderr
            .take()
            .map(|stream| spawn_bounded_stderr_capture(stream, Arc::clone(&stderr)));

        let started = Instant::now();
        loop {
            if let Some(status) = child.try_wait().map_err(|err| {
                VMError::StartFailed(format!("Failed to inspect QEMU startup status: {err}"))
            })? {
                finish_stderr_capture(stderr_task).await;
                return Err(VMError::StartFailed(format!(
                    "QEMU process exited with status {}: {}",
                    status,
                    captured_stderr(&stderr)
                )));
            }

            if !host_forward_port_available(self.config.ssh_port)? {
                sleep(QEMU_STARTUP_STABILITY_GRACE).await;
                if let Some(status) = child.try_wait().map_err(|err| {
                    VMError::StartFailed(format!("Failed to inspect QEMU startup status: {err}"))
                })? {
                    finish_stderr_capture(stderr_task).await;
                    return Err(VMError::StartFailed(format!(
                        "QEMU process exited with status {}: {}",
                        status,
                        captured_stderr(&stderr)
                    )));
                }

                info!(
                    "VM {} started successfully with foreground PID {}",
                    self.config.name, qemu_pid
                );
                self.qemu_pid = Some(qemu_pid);
                self.process = Some(child);
                self.stderr_task = stderr_task;
                return Ok(());
            }

            if started.elapsed() >= QEMU_STARTUP_TIMEOUT {
                let cleanup = terminate_tracked_child(
                    &mut child,
                    qemu_pid,
                    Duration::ZERO,
                    QEMU_FORCE_KILL_TIMEOUT,
                )
                .await;
                if cleanup.is_ok() {
                    finish_stderr_capture(stderr_task).await;
                } else {
                    abort_stderr_capture(stderr_task);
                }
                return Err(VMError::StartFailed(format!(
                    "Timeout waiting for foreground QEMU to claim SSH forwarding port {} after {:?}; cleanup: {}; stderr: {}",
                    self.config.ssh_port,
                    QEMU_STARTUP_TIMEOUT,
                    cleanup
                        .err()
                        .map_or_else(|| "process terminated".to_string(), |err| err.to_string()),
                    captured_stderr(&stderr)
                )));
            }

            sleep(Duration::from_millis(50)).await;
        }
    }

    /// Wait for SSH to become available on the VM.
    ///
    /// This method polls the SSH port until:
    /// - A TCP connection can be established
    /// - An SSH handshake succeeds
    /// - Or the timeout is reached
    ///
    /// # Connection Strategy
    ///
    /// We use a two-phase approach:
    /// 1. TCP connectivity check (port is open)
    /// 2. SSH command execution verification (SSH service is ready)
    ///
    /// This ensures the VM is not just network-accessible but actually ready
    /// to accept SSH commands.
    ///
    /// # Arguments
    ///
    /// * `timeout_duration` - Maximum time to wait for SSH availability
    ///
    /// # Errors
    ///
    /// Returns `VMError::SSHTimeout` if SSH does not become available within
    /// the specified timeout.
    ///
    /// # Example
    ///
    /// ```no_run
    /// # use ah_harness_vm::{VMConfig, VMInstance};
    /// # use std::path::PathBuf;
    /// # use std::time::Duration;
    /// # tokio_test::block_on(async {
    /// # let config = VMConfig {
    /// #     name: "test".to_string(),
    /// #     vm_package: "ubuntu-2404-vm".to_string(),
    /// #     ssh_port: 2224,
    /// #     ssh_username: "agent".to_string(),
    /// #     ssh_key_path: PathBuf::from("./result/ssh-key/id_ed25519"),
    /// # };
    /// # let mut vm = VMInstance::new(config).unwrap();
    /// # vm.start().await.unwrap();
    /// vm.wait_for_ssh(Duration::from_secs(120))
    ///     .await
    ///     .expect("SSH did not become available");
    /// # });
    /// ```
    pub async fn wait_for_ssh(&self, timeout_duration: Duration) -> Result<(), VMError> {
        info!(
            "Waiting for SSH on port {} (timeout: {:?})",
            self.config.ssh_port, timeout_duration
        );

        // Polling interval for SSH checks.
        // We start with 2 second intervals to balance responsiveness and CPU usage.
        let poll_interval = Duration::from_secs(2);
        let start = std::time::Instant::now();

        loop {
            // Check if we've exceeded the timeout.
            if start.elapsed() >= timeout_duration {
                return Err(VMError::SSHTimeout(timeout_duration));
            }

            // Phase 1: Check if the port is open (TCP connection succeeds).
            debug!(
                "Attempting TCP connection to localhost:{}",
                self.config.ssh_port
            );
            match timeout(
                Duration::from_secs(5),
                TcpStream::connect(("localhost", self.config.ssh_port)),
            )
            .await
            {
                Ok(Ok(_stream)) => {
                    debug!("TCP connection successful, trying SSH handshake");

                    // Phase 2: Try to execute a simple SSH command.
                    // We use "echo ready" as a canary command to verify SSH is functional.
                    if self.test_ssh_connection().await {
                        info!("SSH is available on port {}", self.config.ssh_port);
                        return Ok(());
                    } else {
                        debug!("SSH connection failed, retrying...");
                    }
                }
                Ok(Err(e)) => {
                    debug!("TCP connection failed: {}, retrying...", e);
                }
                Err(_) => {
                    debug!("TCP connection timeout, retrying...");
                }
            }

            // Wait before the next poll attempt.
            sleep(poll_interval).await;
        }
    }

    /// Test SSH connection by executing a simple command.
    ///
    /// This method attempts to run `echo ready` via SSH and returns true if
    /// the command succeeds. This verifies that:
    /// - SSH service is running
    /// - Authentication works (key-based)
    /// - Shell is available for command execution
    ///
    /// # Returns
    ///
    /// `true` if the SSH command succeeds, `false` otherwise.
    async fn test_ssh_connection(&self) -> bool {
        // Construct the SSH command.
        // We disable strict host key checking for test environments (not production).
        // We also disable password authentication to ensure key-based auth works.
        let output = Command::new("ssh")
            .args([
                "-p",
                &self.config.ssh_port.to_string(),
                "-o",
                "StrictHostKeyChecking=no",
                "-o",
                "UserKnownHostsFile=/dev/null",
                "-o",
                "PasswordAuthentication=no",
                "-o",
                "ConnectTimeout=5",
                "-i",
                &self.config.ssh_key_path.display().to_string(),
                &format!("{}@localhost", self.config.ssh_username),
                "echo",
                "ready",
            ])
            .output()
            .await;

        match output {
            Ok(output) if output.status.success() => {
                let stdout = String::from_utf8_lossy(&output.stdout);
                stdout.trim() == "ready"
            }
            Ok(output) => {
                debug!(
                    "SSH command failed with status {}: {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr)
                );
                false
            }
            Err(e) => {
                debug!("Failed to execute SSH command: {}", e);
                false
            }
        }
    }

    /// Execute a command on the VM via SSH.
    ///
    /// This method runs an arbitrary command on the VM and returns its output.
    /// The command is executed via SSH with the configured credentials.
    ///
    /// # Arguments
    ///
    /// * `command` - The shell command to execute on the VM
    /// * `timeout_duration` - Maximum time to wait for command completion
    ///
    /// # Returns
    ///
    /// Returns the standard output of the command as a `String` on success.
    ///
    /// # Errors
    ///
    /// Returns:
    /// - `VMError::CommandTimeout` if the command exceeds the timeout
    /// - `VMError::CommandFailed` if the command exits with non-zero status
    /// - `VMError::ProcessNotRunning` if the VM is not running
    /// - `VMError::IoError` if SSH execution fails
    ///
    /// Transient SSH connection failures are retried a few times within the
    /// provided timeout to avoid flakiness during VM boot.
    ///
    /// # Example
    ///
    /// ```no_run
    /// # use ah_harness_vm::{VMConfig, VMInstance};
    /// # use std::path::PathBuf;
    /// # use std::time::Duration;
    /// # tokio_test::block_on(async {
    /// # let config = VMConfig {
    /// #     name: "test".to_string(),
    /// #     vm_package: "ubuntu-2404-vm".to_string(),
    /// #     ssh_port: 2224,
    /// #     ssh_username: "agent".to_string(),
    /// #     ssh_key_path: PathBuf::from("./result/ssh-key/id_ed25519"),
    /// # };
    /// # let mut vm = VMInstance::new(config).unwrap();
    /// # vm.start().await.unwrap();
    /// # vm.wait_for_ssh(Duration::from_secs(120)).await.unwrap();
    /// let output = vm.exec("uname -a", Duration::from_secs(30))
    ///     .await
    ///     .expect("Failed to execute command");
    /// println!("Output: {}", output);
    /// # });
    /// ```
    pub async fn exec(&self, command: &str, timeout_duration: Duration) -> Result<String, VMError> {
        info!("Executing command on VM {}: {}", self.config.name, command);

        // Verify VM is running before attempting to execute commands.
        if !self.is_running() {
            return Err(VMError::ProcessNotRunning);
        }

        let deadline = Instant::now() + timeout_duration;
        let mut attempt = 0;
        let max_attempts = 3;

        loop {
            attempt += 1;
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(VMError::CommandTimeout(timeout_duration));
            }

            // Construct the SSH command with the user's command passed as arguments.
            // We use the same SSH options as test_ssh_connection() for consistency.
            // The command is passed as a single argument to preserve quoting and escaping.
            let ssh_future = Command::new("ssh")
                .args([
                    "-p",
                    &self.config.ssh_port.to_string(),
                    "-o",
                    "StrictHostKeyChecking=no",
                    "-o",
                    "UserKnownHostsFile=/dev/null",
                    "-o",
                    "PasswordAuthentication=no",
                    "-o",
                    "ConnectTimeout=5",
                    "-i",
                    &self.config.ssh_key_path.display().to_string(),
                    &format!("{}@localhost", self.config.ssh_username),
                    command,
                ])
                .output();

            // Apply timeout to the SSH command execution.
            // This ensures long-running or hung commands don't block indefinitely.
            let output = match timeout(remaining, ssh_future).await {
                Ok(Ok(output)) => output,
                Ok(Err(e)) => {
                    // SSH command failed to execute (e.g., ssh binary not found, permission denied).
                    return Err(VMError::IoError(e));
                }
                Err(_) => {
                    // Timeout elapsed before command completed.
                    return Err(VMError::CommandTimeout(timeout_duration));
                }
            };

            // Check the exit status of the command.
            // Non-zero exit codes indicate command failure.
            if !output.status.success() {
                let exit_code = output.status.code().unwrap_or(-1);
                let stderr = String::from_utf8_lossy(&output.stderr).to_string();

                if exit_code == 255
                    && attempt < max_attempts
                    && Self::is_transient_ssh_error(&stderr)
                {
                    debug!(
                        "Transient SSH failure (attempt {}/{}), retrying: {}",
                        attempt, max_attempts, stderr
                    );
                    sleep(Duration::from_secs(2)).await;
                    continue;
                }

                debug!("Command failed with exit code {}: {}", exit_code, stderr);

                return Err(VMError::CommandFailed { exit_code, stderr });
            }

            // Command succeeded, return stdout.
            // We preserve the output as-is (including trailing newlines) for maximum fidelity.
            let stdout = String::from_utf8_lossy(&output.stdout).to_string();

            debug!(
                "Command completed successfully, output length: {} bytes",
                stdout.len()
            );

            return Ok(stdout);
        }
    }

    fn is_transient_ssh_error(stderr: &str) -> bool {
        let stderr = stderr.to_lowercase();
        [
            "connection timed out",
            "connection refused",
            "connection closed",
            "connection reset",
            "no route to host",
            "kex_exchange_identification",
            "broken pipe",
        ]
        .iter()
        .any(|pattern| stderr.contains(pattern))
    }

    /// Enroll the VM as a follower in a fleet.
    ///
    /// This method executes `/usr/local/bin/ah-followerd` on the VM to generate
    /// an enrollment record. The ah-followerd binary must have been deployed to
    /// the VM (e.g., via M3's cloud-init integration).
    ///
    /// # Arguments
    ///
    /// * `fleet` - Fleet name to enroll into (e.g., "default", "test-fleet")
    /// * `follower_name` - Optional name for the follower (defaults to VM name)
    /// * `os_type` - Operating system type ("linux", "macos", or "windows")
    /// * `timeout_duration` - Maximum time to wait for enrollment command
    ///
    /// # Returns
    ///
    /// Returns an `EnrollmentRecord` containing the host information and enrollment timestamp.
    ///
    /// # Errors
    ///
    /// Returns:
    /// - `VMError::CommandFailed` if ah-followerd exits with non-zero status
    /// - `VMError::CommandTimeout` if enrollment exceeds the timeout
    /// - `VMError::ProcessNotRunning` if the VM is not running
    /// - `VMError::Other` if JSON parsing fails
    ///
    /// # Example
    ///
    /// ```no_run
    /// # use ah_harness_vm::{VMConfig, VMInstance};
    /// # use std::path::PathBuf;
    /// # use std::time::Duration;
    /// # tokio_test::block_on(async {
    /// # let config = VMConfig {
    /// #     name: "test".to_string(),
    /// #     vm_package: "ubuntu-2404-vm".to_string(),
    /// #     ssh_port: 2224,
    /// #     ssh_username: "agent".to_string(),
    /// #     ssh_key_path: PathBuf::from("./result/ssh-key/id_ed25519"),
    /// # };
    /// # let mut vm = VMInstance::new(config).unwrap();
    /// # vm.start().await.unwrap();
    /// # vm.wait_for_ssh(Duration::from_secs(120)).await.unwrap();
    /// let record = vm.enroll_follower(
    ///     "test-fleet",
    ///     None,  // Use VM name
    ///     "linux",
    ///     Duration::from_secs(30)
    /// )
    /// .await
    /// .expect("Failed to enroll follower");
    /// println!("Enrolled: {}", record.host.name);
    /// # });
    /// ```
    pub async fn enroll_follower(
        &self,
        fleet: &str,
        follower_name: Option<&str>,
        os_type: &str,
        timeout_duration: Duration,
    ) -> Result<EnrollmentRecord, VMError> {
        info!(
            "Enrolling VM {} as follower in fleet {}",
            self.config.name, fleet
        );

        // Use the VM's name as the follower name if not specified.
        let name = follower_name.unwrap_or(&self.config.name);

        // Construct the ah-followerd command.
        // We assume ah-followerd was deployed to /usr/local/bin via cloud-init (M3).
        // The command outputs JSON to stdout which we'll parse.
        let command = format!(
            "/usr/local/bin/ah-followerd --fleet {} --name {} --os {} --mock-exec=true --non-interactive=true",
            shell_escape(fleet),
            shell_escape(name),
            shell_escape(os_type)
        );

        // Execute the enrollment command via SSH.
        let output = self
            .exec(&command, timeout_duration)
            .await
            .context("Failed to execute ah-followerd")?;

        // Log the raw output for debugging.
        debug!(
            "ah-followerd raw output ({} bytes): {:?}",
            output.len(),
            output
        );

        // Parse the JSON output.
        // The ah-followerd binary may output log lines before the JSON enrollment record.
        // We need to find the line that contains the JSON (starts with '{').
        let json_line =
            output.lines().find(|line| line.trim_start().starts_with('{')).ok_or_else(|| {
                anyhow::anyhow!(
                    "No JSON line found in ah-followerd output. Full output: {}",
                    output
                )
            })?;

        let record: EnrollmentRecord = serde_json::from_str(json_line.trim())
            .context("Failed to parse enrollment record JSON")
            .map_err(VMError::Other)?;

        info!(
            "Successfully enrolled {} (OS: {:?}) in fleet {}",
            record.host.name, record.host.os, fleet
        );

        Ok(record)
    }

    /// Stop the VM cleanly.
    ///
    /// This method terminates the QEMU process and verifies that no orphan
    /// processes remain. The shutdown sequence is:
    ///
    /// 1. Send SIGTERM to the QEMU process (graceful shutdown)
    /// 2. Wait up to 10 seconds for the process to exit
    /// 3. If still running, send SIGKILL (force kill)
    /// 4. Verify no QEMU processes remain
    ///
    /// # Process Cleanup
    ///
    /// The implementation ensures complete cleanup:
    /// - QEMU process is terminated
    /// - All child processes are cleaned up
    /// - The process list is checked to verify no orphans
    ///
    /// # Errors
    ///
    /// Returns `VMError::StopFailed` if:
    /// - The VM is not running
    /// - The process cannot be terminated
    /// - Orphan processes are detected after termination
    ///
    /// # Example
    ///
    /// ```no_run
    /// # use ah_harness_vm::{VMConfig, VMInstance};
    /// # use std::path::PathBuf;
    /// # tokio_test::block_on(async {
    /// # let config = VMConfig {
    /// #     name: "test".to_string(),
    /// #     vm_package: "ubuntu-2404-vm".to_string(),
    /// #     ssh_port: 2224,
    /// #     ssh_username: "agent".to_string(),
    /// #     ssh_key_path: PathBuf::from("./result/ssh-key/id_ed25519"),
    /// # };
    /// # let mut vm = VMInstance::new(config).unwrap();
    /// # vm.start().await.unwrap();
    /// vm.stop().await.expect("Failed to stop VM");
    /// # });
    /// ```
    pub async fn stop(&mut self) -> Result<(), VMError> {
        info!("Stopping VM: {}", self.config.name);

        let Some(mut child) = self.process.take() else {
            warn!("VM {} is not running", self.config.name);
            return Err(VMError::ProcessNotRunning);
        };
        let Some(pid) = self.qemu_pid.take() else {
            abort_stderr_capture(self.stderr_task.take());
            let _ = child.start_kill();
            let _ = child.wait().await;
            return Err(VMError::ProcessNotRunning);
        };

        info!("Terminating QEMU process with PID {}", pid);

        let termination = terminate_tracked_child(
            &mut child,
            pid,
            QEMU_SHUTDOWN_TIMEOUT,
            QEMU_FORCE_KILL_TIMEOUT,
        )
        .await;
        if termination.is_ok() {
            finish_stderr_capture(self.stderr_task.take()).await;
        } else {
            abort_stderr_capture(self.stderr_task.take());
        }
        termination?;

        // Verify no orphan QEMU processes remain.
        // This is critical to prevent resource leaks in test environments.
        if self.has_orphan_qemu_processes().await {
            return Err(VMError::StopFailed(
                "Orphan QEMU processes detected after VM stop".to_string(),
            ));
        }

        info!("VM {} stopped successfully", self.config.name);
        Ok(())
    }

    /// Check if there are any orphan QEMU processes running for this VM.
    ///
    /// This method searches for qemu-system-x86_64 processes that reference
    /// this VM's result path. It avoids flagging other concurrently running
    /// VMs as orphans.
    async fn has_orphan_qemu_processes(&self) -> bool {
        let vm_result_paths = vm_result_path_candidates(&self.vm_result_path);
        let vm_result_path_refs = vm_result_paths.iter().map(String::as_str).collect::<Vec<_>>();

        let output = Command::new("ps").args(["-eo", "pid,args"]).output().await;

        match output {
            Ok(output) if output.status.success() => {
                let stdout = String::from_utf8_lossy(&output.stdout);
                !owned_qemu_pids_from_ps(&stdout, &vm_result_path_refs, self.config.ssh_port)
                    .is_empty()
            }
            _ => false,
        }
    }

    /// Check if the VM is currently running.
    ///
    /// # Returns
    ///
    /// `true` if the VM process is active, `false` otherwise.
    pub fn is_running(&self) -> bool {
        self.process.is_some() && self.qemu_pid.is_some()
    }

    /// Get the SSH port for this VM.
    pub fn ssh_port(&self) -> u16 {
        self.config.ssh_port
    }

    /// Get the SSH username for this VM.
    pub fn ssh_username(&self) -> &str {
        &self.config.ssh_username
    }

    /// Get the path to the SSH key for this VM.
    pub fn ssh_key_path(&self) -> &Path {
        &self.config.ssh_key_path
    }
}

// Implement Drop to ensure cleanup even if stop() is not called explicitly.
// This provides defense-in-depth against resource leaks.
impl Drop for VMInstance {
    fn drop(&mut self) {
        if let Some(stderr_task) = self.stderr_task.take() {
            stderr_task.abort();
        }

        let Some(mut child) = self.process.take() else {
            self.qemu_pid = None;
            return;
        };

        let child_pid = child.id().map(|pid| pid as i32);
        if self.qemu_pid != child_pid {
            warn!(
                vm = %self.config.name,
                cached_pid = ?self.qemu_pid,
                child_pid = ?child_pid,
                "VM process state disagreed during Drop; using the owned child handle"
            );
        }
        self.qemu_pid = None;

        if let Some(pid) = child_pid {
            warn!(
                "VMInstance for {} dropped while running, terminating process {}",
                self.config.name, pid
            );
        }

        if let Err(err) = terminate_tracked_child_blocking(
            &mut child,
            QEMU_DROP_SHUTDOWN_TIMEOUT,
            QEMU_FORCE_KILL_TIMEOUT,
        ) {
            warn!(
                vm = %self.config.name,
                error = %err,
                "failed to synchronously terminate QEMU during Drop"
            );
        }
    }
}

fn build_vm_package_at_link(vm_package: &str, out_link: &Path) -> Result<PathBuf, VMError> {
    let output = std::process::Command::new("nix")
        .args(["build", &format!(".#{}", vm_package), "-o"])
        .arg(out_link)
        .reliable_output()
        .context("Failed to execute nix build command")?;
    if !output.status.success() {
        return Err(VMError::BuildFailed(format!(
            "nix build .#{} failed: {}",
            vm_package,
            String::from_utf8_lossy(&output.stderr)
        )));
    }

    let package_path = std::fs::canonicalize(out_link).map_err(|error| {
        VMError::RuntimeDiskPreparationFailed(format!(
            "resolve Nix output link {}: {error}",
            out_link.display()
        ))
    })?;
    if package_path.is_dir() {
        Ok(package_path)
    } else {
        Err(VMError::RuntimeDiskPreparationFailed(format!(
            "Nix output is not a VM package directory: {}",
            package_path.display()
        )))
    }
}

fn create_ephemeral_runtime_dir(
    runtime_root: &Path,
    vm_name: &str,
) -> Result<tempfile::TempDir, VMError> {
    std::fs::create_dir_all(runtime_root).map_err(|error| {
        VMError::RuntimeDiskPreparationFailed(format!(
            "create runtime root {}: {error}",
            runtime_root.display()
        ))
    })?;

    let prefix = format!(
        "{}-",
        vm_name
            .chars()
            .map(
                |ch| if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                    ch
                } else {
                    '_'
                }
            )
            .collect::<String>()
    );
    tempfile::Builder::new()
        .prefix(&prefix)
        .tempdir_in(runtime_root)
        .map_err(|error| {
            VMError::RuntimeDiskPreparationFailed(format!(
                "create owned runtime directory in {}: {error}",
                runtime_root.display()
            ))
        })
}

#[cfg(test)]
// Called only from `#[cfg(target_os = "linux")]` tests, so it is genuinely
// dead on every other platform's lib AND test build. Gate it to match its
// callers rather than silencing the lint.
#[cfg(target_os = "linux")]
fn stage_ephemeral_vm_tree(
    package_path: &Path,
    runtime_root: &Path,
    vm_name: &str,
    disk_gib: u32,
    qemu_img: &Path,
) -> Result<tempfile::TempDir, VMError> {
    let runtime_dir = create_ephemeral_runtime_dir(runtime_root, vm_name)?;
    populate_ephemeral_vm_tree(runtime_dir.path(), package_path, disk_gib, qemu_img)?;
    Ok(runtime_dir)
}

fn populate_ephemeral_vm_tree(
    runtime_path: &Path,
    package_path: &Path,
    disk_gib: u32,
    qemu_img: &Path,
) -> Result<(), VMError> {
    if disk_gib == 0 {
        return Err(VMError::RuntimeDiskPreparationFailed(
            "virtual disk size must be greater than zero".to_string(),
        ));
    }

    std::fs::create_dir_all(runtime_path.join("bin"))?;
    std::fs::create_dir_all(runtime_path.join("ssh-key"))?;
    std::fs::create_dir_all(runtime_path.join("qemu-tmp"))?;

    for (source, destination) in [
        (
            package_path.join("bin/run-vm"),
            runtime_path.join("bin/run-vm"),
        ),
        (package_path.join("seed.iso"), runtime_path.join("seed.iso")),
        (
            package_path.join("ssh-key/id_ed25519"),
            runtime_path.join("ssh-key/id_ed25519"),
        ),
        (
            package_path.join("ssh-key/id_ed25519.pub"),
            runtime_path.join("ssh-key/id_ed25519.pub"),
        ),
    ] {
        std::fs::copy(&source, &destination).map_err(|error| {
            VMError::RuntimeDiskPreparationFailed(format!(
                "copy {} to {}: {error}",
                source.display(),
                destination.display()
            ))
        })?;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let private_key = runtime_path.join("ssh-key/id_ed25519");
        std::fs::set_permissions(&private_key, std::fs::Permissions::from_mode(0o600)).map_err(
            |error| {
                VMError::RuntimeDiskPreparationFailed(format!(
                    "secure copied SSH private key {}: {error}",
                    private_key.display()
                ))
            },
        )?;
    }

    let base_disk = package_path.join("disk.qcow2");
    let runtime_disk = runtime_path.join("disk.qcow2");
    if !base_disk.is_file() {
        return Err(VMError::RuntimeDiskPreparationFailed(format!(
            "VM package has no base disk at {}",
            base_disk.display()
        )));
    }
    let output = std::process::Command::new(qemu_img)
        .args(["create", "-f", "qcow2", "-F", "qcow2", "-b"])
        .arg(&base_disk)
        .arg(&runtime_disk)
        .arg(format!("{disk_gib}G"))
        .reliable_output()
        .map_err(|error| {
            VMError::RuntimeDiskPreparationFailed(format!(
                "execute {}: {error}",
                qemu_img.display()
            ))
        })?;
    if !output.status.success() {
        return Err(VMError::RuntimeDiskPreparationFailed(format!(
            "{} failed while creating {} GiB sparse overlay: {}",
            qemu_img.display(),
            disk_gib,
            String::from_utf8_lossy(&output.stderr)
        )));
    }

    Ok(())
}

fn qemu_start_failed_due_to_hostfwd_port_conflict(message: &str) -> bool {
    message.contains("hostfwd=") && message.contains("Could not set up host forwarding rule")
}

fn qemu_host_forward_conflict(ssh_port: u16) -> VMError {
    VMError::StartFailed(format!(
        "QEMU process could not start with -netdev user,id=net0,hostfwd=tcp::{ssh_port}-:22: \
         Could not set up host forwarding rule 'tcp::{ssh_port}-:22'"
    ))
}

fn host_forward_port_available(ssh_port: u16) -> Result<bool, VMError> {
    match TcpListener::bind(("0.0.0.0", ssh_port)) {
        Ok(_listener) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::AddrInUse => Ok(false),
        Err(err) => Err(VMError::StartFailed(format!(
            "Failed to inspect SSH forwarding port {ssh_port}: {err}"
        ))),
    }
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn qemu_launch_command(run_vm_script: &Path) -> Command {
    let mut command = Command::new(run_vm_script);
    let expected_parent = nix::unistd::Pid::this();

    // SAFETY: `set_pdeathsig` and `getppid` are syscall wrappers. The closure
    // performs no allocation between fork and exec; fixed errno values carry
    // failures back through `Command::spawn`.
    // See: https://man7.org/linux/man-pages/man2/PR_SET_PDEATHSIG.2const.html
    unsafe {
        command.as_std_mut().pre_exec(move || {
            nix::sys::prctl::set_pdeathsig(nix::sys::signal::Signal::SIGKILL)
                .map_err(|errno| std::io::Error::from_raw_os_error(errno as i32))?;
            if nix::unistd::getppid() != expected_parent {
                return Err(std::io::Error::from_raw_os_error(libc::ECHILD));
            }
            Ok(())
        });
    }
    command
}

#[cfg(not(target_os = "linux"))]
fn qemu_launch_command(run_vm_script: &Path) -> Command {
    Command::new(run_vm_script)
}

fn spawn_bounded_stderr_capture(
    mut stream: tokio::process::ChildStderr,
    stderr: Arc<Mutex<Vec<u8>>>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut chunk = [0_u8; 4096];
        loop {
            let read = match stream.read(&mut chunk).await {
                Ok(0) | Err(_) => return,
                Ok(read) => read,
            };
            let mut tail = stderr.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            tail.extend_from_slice(&chunk[..read]);
            if tail.len() > QEMU_STDERR_TAIL_LIMIT {
                let excess = tail.len() - QEMU_STDERR_TAIL_LIMIT;
                tail.drain(..excess);
            }
        }
    })
}

async fn finish_stderr_capture(stderr_task: Option<JoinHandle<()>>) {
    if let Some(stderr_task) = stderr_task {
        let _ = stderr_task.await;
    }
}

fn abort_stderr_capture(stderr_task: Option<JoinHandle<()>>) {
    if let Some(stderr_task) = stderr_task {
        stderr_task.abort();
    }
}

fn captured_stderr(stderr: &Arc<Mutex<Vec<u8>>>) -> String {
    let tail = stderr.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if tail.is_empty() {
        "no stderr output".to_string()
    } else {
        String::from_utf8_lossy(&tail).into_owned()
    }
}

async fn terminate_tracked_child(
    child: &mut Child,
    pid: i32,
    shutdown_timeout: Duration,
    force_kill_timeout: Duration,
) -> Result<(), VMError> {
    if child
        .try_wait()
        .map_err(|err| VMError::StopFailed(format!("Failed to inspect PID {pid}: {err}")))?
        .is_some()
    {
        return Ok(());
    }

    // SIGTERM allows QEMU to flush its runtime state before exiting on Unix.
    // Windows starts termination through the owned process handle instead.
    // See: https://www.gnu.org/software/libc/manual/html_node/Termination-Signals.html
    if let Err(err) = request_qemu_shutdown(child, pid) {
        warn!("Failed to request shutdown of QEMU child {}: {}", pid, err);
    }

    match timeout(shutdown_timeout, child.wait()).await {
        Ok(Ok(_status)) => {
            info!("QEMU process {} has exited", pid);
            return Ok(());
        }
        Ok(Err(err)) => {
            return Err(VMError::StopFailed(format!(
                "Failed to wait for QEMU process {pid}: {err}"
            )));
        }
        Err(_) => {
            warn!(
                "QEMU process {} did not exit after its shutdown request, force-killing it",
                pid
            );
        }
    }

    if force_kill_or_reap_exited_child(child, pid)? {
        return Ok(());
    }
    match timeout(force_kill_timeout, child.wait()).await {
        Ok(Ok(_status)) => Ok(()),
        Ok(Err(err)) => Err(VMError::StopFailed(format!(
            "Failed to reap QEMU process {pid} after SIGKILL: {err}"
        ))),
        Err(_) => Err(VMError::StopFailed(format!(
            "QEMU process {pid} was not reaped within {force_kill_timeout:?} after SIGKILL"
        ))),
    }
}

fn terminate_tracked_child_blocking(
    child: &mut Child,
    shutdown_timeout: Duration,
    force_kill_timeout: Duration,
) -> Result<(), VMError> {
    if child
        .try_wait()
        .map_err(|err| VMError::StopFailed(format!("Failed to inspect QEMU child: {err}")))?
        .is_some()
    {
        return Ok(());
    }

    let pid = child
        .id()
        .ok_or_else(|| VMError::StopFailed("Running QEMU child had no process ID".to_string()))?
        as i32;

    // On Unix, a child reported as running remains unreaped, so its PID cannot
    // be reused before the next `try_wait`. Windows has no SIGTERM equivalent,
    // so shutdown starts through its owned process handle there.
    if let Err(err) = request_qemu_shutdown(child, pid) {
        warn!("Failed to request shutdown of QEMU child {}: {}", pid, err);
    }

    if poll_tracked_child_blocking(child, pid, shutdown_timeout)? {
        return Ok(());
    }

    warn!(
        "QEMU child {} did not exit after its shutdown request, force-killing the owned child",
        pid
    );
    if force_kill_or_reap_exited_child(child, pid)? {
        return Ok(());
    }

    if poll_tracked_child_blocking(child, pid, force_kill_timeout)? {
        Ok(())
    } else {
        Err(VMError::StopFailed(format!(
            "QEMU child {pid} was not reaped within {force_kill_timeout:?} after force-kill"
        )))
    }
}

fn force_kill_or_reap_exited_child(child: &mut Child, pid: i32) -> Result<bool, VMError> {
    let Err(kill_err) = child.start_kill() else {
        return Ok(false);
    };

    match child.try_wait() {
        Ok(Some(_status)) => Ok(true),
        Ok(None) => Err(VMError::StopFailed(format!(
            "Failed to force-kill QEMU child {pid}: {kill_err}"
        ))),
        Err(wait_err) => Err(VMError::StopFailed(format!(
            "Failed to force-kill QEMU child {pid}: {kill_err}; \
             failed to inspect it afterward: {wait_err}"
        ))),
    }
}

fn poll_tracked_child_blocking(
    child: &mut Child,
    pid: i32,
    wait: Duration,
) -> Result<bool, VMError> {
    let started = Instant::now();
    loop {
        if child
            .try_wait()
            .map_err(|err| VMError::StopFailed(format!("Failed to reap QEMU child {pid}: {err}")))?
            .is_some()
        {
            return Ok(true);
        }
        let remaining = wait.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Ok(false);
        }
        std::thread::sleep(QEMU_DROP_POLL_INTERVAL.min(remaining));
    }
}

fn owned_qemu_pids_from_ps(ps_output: &str, vm_result_paths: &[&str], ssh_port: u16) -> Vec<i32> {
    ps_output
        .lines()
        .filter_map(|line| {
            let line = line.trim_start();
            let (pid, args) = line.split_once(char::is_whitespace)?;
            let pid = pid.parse::<i32>().ok()?;
            qemu_args_match_vm(args, vm_result_paths, ssh_port).then_some(pid)
        })
        .collect()
}

#[cfg(test)]
fn owned_qemu_pids_from_ps_for_paths(
    ps_output: &str,
    vm_result_paths: &[&str],
    ssh_port: u16,
) -> Vec<i32> {
    owned_qemu_pids_from_ps(ps_output, vm_result_paths, ssh_port)
}

fn vm_result_path_candidates(vm_result_path: &Path) -> Vec<String> {
    fn push_candidate(candidates: &mut Vec<String>, path: PathBuf) {
        let candidate = path.to_string_lossy().to_string();
        if !candidate.is_empty() && !candidates.contains(&candidate) {
            candidates.push(candidate);
        }
    }

    let mut candidates = Vec::new();
    push_candidate(&mut candidates, vm_result_path.to_path_buf());

    if !vm_result_path.is_absolute() {
        if let Ok(current_dir) = std::env::current_dir() {
            push_candidate(&mut candidates, current_dir.join(vm_result_path));
        }
    }

    if let Ok(canonical) = std::fs::canonicalize(vm_result_path) {
        push_candidate(&mut candidates, canonical);
    }

    candidates
}

fn qemu_args_match_vm(args: &str, vm_result_paths: &[&str], ssh_port: u16) -> bool {
    args.contains("qemu-system-")
        && vm_result_paths.iter().any(|path| args.contains(path))
        && qemu_args_match_host_forward(args, ssh_port)
}

fn qemu_args_match_host_forward(args: &str, ssh_port: u16) -> bool {
    let port = ssh_port.to_string();
    args.split_whitespace().flat_map(|token| token.split(',')).any(|part| {
        part.strip_prefix("hostfwd=tcp:").is_some_and(|rule| {
            rule.ends_with("-:22")
                && (rule.contains(&format!(":{port}-")) || rule.starts_with(&format!("{port}-")))
        })
    })
}

fn pick_available_host_forward_port() -> Result<u16, VMError> {
    TcpListener::bind("0.0.0.0:0")
        .and_then(|listener| listener.local_addr())
        .map(|addr| addr.port())
        .map_err(|err| VMError::StartFailed(format!("Failed to allocate retry SSH port: {err}")))
}

#[cfg(unix)]
fn request_qemu_shutdown(_child: &mut Child, pid: i32) -> std::result::Result<(), String> {
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(pid),
        nix::sys::signal::Signal::SIGTERM,
    )
    .map_err(|e| e.to_string())
}

#[cfg(windows)]
fn request_qemu_shutdown(child: &mut Child, _pid: i32) -> std::result::Result<(), String> {
    child.start_kill().map_err(|err| err.to_string())
}

#[cfg(all(test, target_os = "linux"))]
fn send_sigkill(pid: i32) -> std::result::Result<(), String> {
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(pid),
        nix::sys::signal::Signal::SIGKILL,
    )
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "linux")]
    use std::fs::{self, OpenOptions};
    #[cfg(target_os = "linux")]
    use std::io::Write;
    #[cfg(target_os = "linux")]
    use std::os::unix::fs::PermissionsExt;
    #[cfg(target_os = "linux")]
    use std::os::unix::process::ExitStatusExt;
    #[cfg(target_os = "linux")]
    use std::time::{SystemTime, UNIX_EPOCH};

    #[cfg(target_os = "linux")]
    const LIFECYCLE_TEST_NAME: &str = "tests::abrupt_harness_exit_terminates_foreground_qemu";
    #[cfg(target_os = "linux")]
    const LIFECYCLE_TEST_ROLE: &str = "AH_QEMU_LIFECYCLE_TEST_ROLE";
    #[cfg(target_os = "linux")]
    const LIFECYCLE_TEST_LOG: &str = "AH_QEMU_LIFECYCLE_TEST_LOG";
    #[cfg(target_os = "linux")]
    const LIFECYCLE_TEST_READY: &str = "AH_QEMU_LIFECYCLE_TEST_READY";
    #[cfg(target_os = "linux")]
    const LIFECYCLE_TEST_PID: &str = "AH_QEMU_LIFECYCLE_TEST_PID";
    #[cfg(target_os = "linux")]
    const LIFECYCLE_TEST_SCRIPT: &str = "AH_QEMU_LIFECYCLE_TEST_SCRIPT";

    #[cfg(target_os = "linux")]
    fn append_lifecycle_test_log_at(log_path: &Path, message: &str) {
        let mut log =
            OpenOptions::new().append(true).open(log_path).expect("open lifecycle test log");
        writeln!(log, "pid={}: {message}", std::process::id()).expect("append lifecycle test log");
    }

    #[cfg(target_os = "linux")]
    fn append_lifecycle_test_log(message: &str) {
        let log_path =
            PathBuf::from(std::env::var_os(LIFECYCLE_TEST_LOG).expect("test log is configured"));
        append_lifecycle_test_log_at(&log_path, message);
    }

    #[cfg(target_os = "linux")]
    fn create_lifecycle_test_log() -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock is after Unix epoch")
            .as_nanos();
        let log_directory = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/logs");
        fs::create_dir_all(&log_directory).expect("create lifecycle test log directory");
        let path = log_directory.join(format!(
            "ah-harness-vm-abrupt-parent-{}-{unique}.log",
            std::process::id()
        ));
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .expect("create unique lifecycle test log");
        path
    }

    #[cfg(target_os = "linux")]
    fn write_fake_qemu_script(
        directory: &Path,
        log_path: &Path,
        ready_path: Option<&Path>,
        ignore_sigterm: bool,
    ) -> PathBuf {
        fs::create_dir_all(directory).expect("create fake QEMU script directory");
        let script = directory.join("run-vm");
        let ready_export = ready_path.map_or_else(String::new, |path| {
            format!(
                "export {LIFECYCLE_TEST_READY}={}\n",
                shell_escape(&path.to_string_lossy())
            )
        });
        let signal_setup = if ignore_sigterm { "trap '' TERM\n" } else { "" };
        fs::write(
            &script,
            format!(
                "#!/bin/sh\n\
                 export {LIFECYCLE_TEST_ROLE}=qemu\n\
                 export {LIFECYCLE_TEST_LOG}={}\n\
                 {ready_export}\
                 {signal_setup}\
                 exec {} --exact {} --nocapture\n",
                shell_escape(&log_path.to_string_lossy()),
                shell_escape(
                    &std::env::current_exe()
                        .expect("resolve current test executable")
                        .to_string_lossy()
                ),
                shell_escape(LIFECYCLE_TEST_NAME)
            ),
        )
        .expect("write fake QEMU launcher");
        let mut permissions = fs::metadata(&script).expect("stat fake QEMU launcher").permissions();
        permissions.set_mode(0o700);
        fs::set_permissions(&script, permissions).expect("make fake QEMU launcher executable");
        script
    }

    #[cfg(target_os = "linux")]
    fn write_failing_qemu_script(directory: &Path) -> PathBuf {
        fs::create_dir_all(directory).expect("create failing QEMU script directory");
        let script = directory.join("run-vm-failure");
        fs::write(
            &script,
            "#!/bin/sh\necho 'intentional fake QEMU startup failure' >&2\nexit 42\n",
        )
        .expect("write failing QEMU launcher");
        let mut permissions =
            fs::metadata(&script).expect("stat failing QEMU launcher").permissions();
        permissions.set_mode(0o700);
        fs::set_permissions(&script, permissions).expect("make failing QEMU launcher executable");
        script
    }

    #[cfg(target_os = "linux")]
    fn wait_for_file(path: &Path, wait: Duration, log_path: &Path) {
        let started = Instant::now();
        while !path.exists() {
            assert!(
                started.elapsed() < wait,
                "timed out waiting for {}; full output log: {} ({} bytes)",
                path.display(),
                log_path.display(),
                fs::metadata(log_path).map(|metadata| metadata.len()).unwrap_or(0)
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[cfg(target_os = "linux")]
    fn process_entry_exists(pid: i32) -> bool {
        Path::new(&format!("/proc/{pid}")).exists()
    }

    #[cfg(target_os = "linux")]
    fn process_is_running(pid: i32) -> bool {
        let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
            return false;
        };
        stat.rsplit_once(')')
            .and_then(|(_, fields)| fields.split_whitespace().next())
            .is_some_and(|state| state != "Z" && state != "X")
    }

    #[cfg(target_os = "linux")]
    fn wait_for_process_exit(pid: i32, wait: Duration, log_path: &Path) {
        let started = Instant::now();
        while process_is_running(pid) {
            assert!(
                started.elapsed() < wait,
                "PID {pid} survived its harness parent; full output log: {} ({} bytes)",
                log_path.display(),
                fs::metadata(log_path).map(|metadata| metadata.len()).unwrap_or(0)
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[cfg(target_os = "linux")]
    struct TestChildGuard {
        child: Option<std::process::Child>,
    }

    #[cfg(target_os = "linux")]
    impl TestChildGuard {
        fn new(child: std::process::Child) -> Self {
            Self { child: Some(child) }
        }

        fn child_mut(&mut self) -> &mut std::process::Child {
            self.child.as_mut().expect("test child is present")
        }

        fn disarm(&mut self) {
            self.child = None;
        }
    }

    #[cfg(target_os = "linux")]
    impl Drop for TestChildGuard {
        fn drop(&mut self) {
            if let Some(child) = self.child.as_mut() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    #[cfg(target_os = "linux")]
    struct TestPidGuard {
        pid: Option<i32>,
    }

    #[cfg(target_os = "linux")]
    impl TestPidGuard {
        fn new(pid: i32) -> Self {
            Self { pid: Some(pid) }
        }

        fn disarm(&mut self) {
            self.pid = None;
        }
    }

    #[cfg(target_os = "linux")]
    impl Drop for TestPidGuard {
        fn drop(&mut self) {
            if let Some(pid) = self.pid {
                let _ = send_sigkill(pid);
            }
        }
    }

    #[cfg(target_os = "linux")]
    fn run_fake_qemu_role() -> ! {
        append_lifecycle_test_log("fake QEMU started");
        let _ssh_listener = std::env::var("AH_VM_SSH_PORT").ok().map(|port| {
            TcpListener::bind(("0.0.0.0", port.parse::<u16>().expect("parse fake SSH port")))
                .expect("bind fake QEMU SSH port")
        });
        if let Some(ready_path) = std::env::var_os(LIFECYCLE_TEST_READY) {
            fs::write(PathBuf::from(ready_path), std::process::id().to_string())
                .expect("write fake QEMU ready file");
        }
        loop {
            std::thread::park();
        }
    }

    #[cfg(target_os = "linux")]
    fn run_harness_parent_role() -> ! {
        append_lifecycle_test_log("abrupt-termination harness started");
        let run_vm_script = PathBuf::from(
            std::env::var_os(LIFECYCLE_TEST_SCRIPT).expect("fake QEMU script is configured"),
        );
        let pid_path =
            PathBuf::from(std::env::var_os(LIFECYCLE_TEST_PID).expect("PID path is configured"));
        let log_path =
            PathBuf::from(std::env::var_os(LIFECYCLE_TEST_LOG).expect("log path is configured"));

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build parent-role runtime");
        let child = runtime.block_on(async {
            let log = OpenOptions::new()
                .append(true)
                .open(&log_path)
                .expect("open fake QEMU output log");
            let mut command = qemu_launch_command(&run_vm_script);
            command
                .env(LIFECYCLE_TEST_ROLE, "qemu")
                .stdout(Stdio::from(
                    log.try_clone().expect("clone fake QEMU output log"),
                ))
                .stderr(Stdio::from(log));
            command.spawn().expect("spawn parent-death-guarded fake QEMU")
        });
        let pid = child.id().expect("fake QEMU has a PID") as i32;
        fs::write(&pid_path, pid.to_string()).expect("write fake QEMU PID");
        append_lifecycle_test_log(&format!("spawned fake QEMU PID {pid}"));

        // Deliberately retain the child without running Drop. The outer test
        // sends SIGKILL to this process to exercise the kernel lifecycle guard.
        std::mem::forget(child);
        drop(runtime);
        loop {
            std::thread::park();
        }
    }

    #[test]
    fn test_vm_config_creation() {
        let config = VMConfig {
            name: "test-vm".to_string(),
            vm_package: "ubuntu-2404-vm".to_string(),
            ssh_port: 2224,
            ssh_username: "agent".to_string(),
            ssh_key_path: PathBuf::from("./result/ssh-key/id_ed25519"),
        };

        assert_eq!(config.name, "test-vm");
        assert_eq!(config.vm_package, "ubuntu-2404-vm");
        assert_eq!(config.ssh_port, 2224);
        assert_eq!(config.ssh_username, "agent");
    }

    #[test]
    fn qemu_host_forward_conflict_detection_matches_qemu_stderr() {
        let stderr = "QEMU process exited with status exit status: 1: \
            qemu-system-x86_64: -netdev user,id=net0,hostfwd=tcp::44347-:22: \
            Could not set up host forwarding rule 'tcp::44347-:22'\n";

        assert!(qemu_start_failed_due_to_hostfwd_port_conflict(stderr));
        assert!(!qemu_start_failed_due_to_hostfwd_port_conflict(
            "QEMU process exited with status exit status: 1: disk image is corrupt"
        ));
        assert!(qemu_start_failed_due_to_hostfwd_port_conflict(
            &qemu_host_forward_conflict(44347).to_string()
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn abrupt_harness_exit_terminates_foreground_qemu() {
        match std::env::var(LIFECYCLE_TEST_ROLE).as_deref() {
            Ok("qemu") => run_fake_qemu_role(),
            Ok("parent") => run_harness_parent_role(),
            _ => {}
        }

        let log_path = create_lifecycle_test_log();
        // Child roles receive this path before they execute any test code, so
        // the file captures the complete multi-process regression output.
        let temp = tempfile::tempdir().expect("create lifecycle test directory");

        append_lifecycle_test_log_at(&log_path, "outer lifecycle regression started");

        let retry_result = temp.path().join("retry-result");
        let retry_ready = temp.path().join("retry-ready");
        write_fake_qemu_script(
            &retry_result.join("bin"),
            &log_path,
            Some(&retry_ready),
            false,
        );
        let occupied_port =
            TcpListener::bind("0.0.0.0:0").expect("reserve initial fake QEMU SSH port");
        let initial_port =
            occupied_port.local_addr().expect("inspect reserved fake QEMU SSH port").port();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build normal-stop runtime");
        runtime.block_on(async {
            let mut vm = VMInstance {
                config: VMConfig {
                    name: "normal-stop-fake-qemu".to_string(),
                    vm_package: "unused-by-regression".to_string(),
                    ssh_port: initial_port,
                    ssh_username: "unused".to_string(),
                    ssh_key_path: PathBuf::from("unused"),
                },
                vm_result_path: retry_result,
                process: None,
                qemu_pid: None,
                stderr_task: None,
                runtime_dir: None,
            };
            vm.start().await.unwrap_or_else(|err| {
                panic!(
                    "fake QEMU failed to start after host-forward retry: {err}; full output log: {} ({} bytes)",
                    log_path.display(),
                    fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0)
                )
            });
            wait_for_file(&retry_ready, Duration::from_secs(10), &log_path);
            let pid = vm.qemu_pid.expect("started fake QEMU has a PID");
            assert_ne!(
                vm.ssh_port(),
                initial_port,
                "occupied host-forward port was not replaced; full output log: {} ({} bytes)",
                log_path.display(),
                fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0)
            );
            assert!(
                vm.is_running() && process_is_running(pid),
                "fake QEMU was not running after retry; full output log: {} ({} bytes)",
                log_path.display(),
                fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0)
            );
            append_lifecycle_test_log_at(
                &log_path,
                &format!("normal stop terminating fake QEMU PID {pid}"),
            );
            vm.stop().await.expect("normal VMInstance shutdown succeeds");
            assert!(
                !process_is_running(pid),
                "normal shutdown did not reap fake QEMU PID {pid}; full output log: {} ({} bytes)",
                log_path.display(),
                fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0)
            );

            let failure_script = write_failing_qemu_script(&temp.path().join("failure"));
            let mut failed_vm = VMInstance {
                config: VMConfig {
                    name: "startup-failure-fake-qemu".to_string(),
                    vm_package: "unused-by-regression".to_string(),
                    ssh_port: pick_available_host_forward_port()
                        .expect("allocate fake startup-failure port"),
                    ssh_username: "unused".to_string(),
                    ssh_key_path: PathBuf::from("unused"),
                },
                vm_result_path: temp.path().to_path_buf(),
                process: None,
                qemu_pid: None,
                stderr_task: None,
                runtime_dir: None,
            };
            let error = failed_vm
                .start_with_script(&failure_script)
                .await
                .expect_err("failing fake QEMU must report a startup error");
            let error = error.to_string();
            append_lifecycle_test_log_at(&log_path, &format!("startup error: {error}"));
            assert!(
                error.contains("status") && error.contains("intentional fake QEMU startup failure"),
                "startup failure omitted exit status or stderr: {error}; full output log: {} ({} bytes)",
                log_path.display(),
                fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0)
            );
            assert!(
                failed_vm.process.is_none() && failed_vm.qemu_pid.is_none(),
                "failed startup retained running state; full output log: {} ({} bytes)",
                log_path.display(),
                fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0)
            );
        });
        drop(occupied_port);

        let abrupt_ready = temp.path().join("abrupt-ready");
        let abrupt_pid = temp.path().join("abrupt-pid");
        let run_vm_script =
            write_fake_qemu_script(&temp.path().join("abrupt"), &log_path, None, false);
        let log = OpenOptions::new()
            .append(true)
            .open(&log_path)
            .expect("open abrupt-parent output log");
        let parent = std::process::Command::new(
            std::env::current_exe().expect("resolve current test executable"),
        )
        .args(["--exact", LIFECYCLE_TEST_NAME, "--nocapture"])
        .env(LIFECYCLE_TEST_ROLE, "parent")
        .env(LIFECYCLE_TEST_LOG, &log_path)
        .env(LIFECYCLE_TEST_READY, &abrupt_ready)
        .env(LIFECYCLE_TEST_PID, &abrupt_pid)
        .env(LIFECYCLE_TEST_SCRIPT, &run_vm_script)
        .stdout(Stdio::from(
            log.try_clone().expect("clone abrupt-parent output log"),
        ))
        .stderr(Stdio::from(log))
        .spawn()
        .expect("spawn disposable harness parent");
        let mut parent = TestChildGuard::new(parent);

        wait_for_file(&abrupt_ready, Duration::from_secs(10), &log_path);
        wait_for_file(&abrupt_pid, Duration::from_secs(10), &log_path);
        let qemu_pid = fs::read_to_string(&abrupt_pid)
            .expect("read fake QEMU PID")
            .trim()
            .parse::<i32>()
            .expect("parse fake QEMU PID");
        let mut qemu_cleanup = TestPidGuard::new(qemu_pid);
        assert!(
            process_is_running(qemu_pid),
            "fake QEMU PID {qemu_pid} was not running before parent termination; full output log: {} ({} bytes)",
            log_path.display(),
            fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0)
        );

        let parent_pid = parent.child_mut().id() as i32;
        append_lifecycle_test_log_at(
            &log_path,
            &format!("sending SIGKILL to harness PID {parent_pid} with fake QEMU PID {qemu_pid}"),
        );
        send_sigkill(parent_pid).expect("SIGKILL disposable harness parent");
        let status = parent.child_mut().wait().expect("reap disposable harness parent");
        parent.disarm();
        assert_eq!(
            status.signal(),
            Some(libc::SIGKILL),
            "harness parent was not abruptly terminated; full output log: {} ({} bytes)",
            log_path.display(),
            fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0)
        );

        wait_for_process_exit(qemu_pid, Duration::from_secs(5), &log_path);
        qemu_cleanup.disarm();
        append_lifecycle_test_log_at(
            &log_path,
            "fake QEMU exited after abrupt harness termination",
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn vm_instance_drop_reaps_owned_child_without_signaling_cached_pid() {
        let log_path = create_lifecycle_test_log();
        let temp = tempfile::tempdir().expect("create Drop lifecycle test directory");
        let sentinel_ready = temp.path().join("sentinel-ready");
        let qemu_ready = temp.path().join("qemu-ready");

        append_lifecycle_test_log_at(&log_path, "VMInstance Drop regression started");
        let log = OpenOptions::new()
            .append(true)
            .open(&log_path)
            .expect("open Drop regression output log");
        let sentinel = std::process::Command::new(
            std::env::current_exe().expect("resolve current test executable"),
        )
        .args(["--exact", LIFECYCLE_TEST_NAME, "--nocapture"])
        .env(LIFECYCLE_TEST_ROLE, "qemu")
        .env(LIFECYCLE_TEST_LOG, &log_path)
        .env(LIFECYCLE_TEST_READY, &sentinel_ready)
        .stdout(Stdio::from(
            log.try_clone().expect("clone Drop regression output log"),
        ))
        .stderr(Stdio::from(log))
        .spawn()
        .expect("spawn unrelated sentinel process");
        let sentinel_pid = sentinel.id() as i32;
        let mut sentinel = TestChildGuard::new(sentinel);
        wait_for_file(&sentinel_ready, Duration::from_secs(10), &log_path);

        let qemu_script = write_fake_qemu_script(
            &temp.path().join("drop"),
            &log_path,
            Some(&qemu_ready),
            true,
        );
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build Drop regression runtime");
        let mut child = runtime.block_on(async {
            let log = OpenOptions::new()
                .append(true)
                .open(&log_path)
                .expect("open fake QEMU output log");
            let mut command = qemu_launch_command(&qemu_script);
            command
                .stdout(Stdio::from(
                    log.try_clone().expect("clone fake QEMU output log"),
                ))
                .stderr(Stdio::from(log))
                .kill_on_drop(true);
            command.spawn().expect("spawn SIGTERM-resistant fake QEMU")
        });
        let qemu_pid = child.id().expect("fake QEMU has a PID") as i32;
        let mut qemu_cleanup = TestPidGuard::new(qemu_pid);
        wait_for_file(&qemu_ready, Duration::from_secs(10), &log_path);
        assert!(
            process_is_running(qemu_pid) && process_is_running(sentinel_pid),
            "test processes were not running before Drop; full output log: {} ({} bytes)",
            log_path.display(),
            fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0)
        );
        assert!(
            !poll_tracked_child_blocking(&mut child, qemu_pid, Duration::ZERO)
                .expect("poll live child at zero-duration boundary"),
            "zero-duration poll incorrectly reported a live child as reaped; \
             full output log: {} ({} bytes)",
            log_path.display(),
            fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0)
        );
        assert!(
            !poll_tracked_child_blocking(&mut child, qemu_pid, Duration::from_nanos(1))
                .expect("poll live child at sub-clock-resolution boundary"),
            "one-nanosecond poll incorrectly reported a live child as reaped; \
             full output log: {} ({} bytes)",
            log_path.display(),
            fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0)
        );
        assert!(
            process_is_running(qemu_pid),
            "deadline-boundary polls changed child state; full output log: {} ({} bytes)",
            log_path.display(),
            fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0)
        );

        let vm = VMInstance {
            config: VMConfig {
                name: "drop-fake-qemu".to_string(),
                vm_package: "unused-by-regression".to_string(),
                ssh_port: pick_available_host_forward_port()
                    .expect("allocate unused fake Drop-test port"),
                ssh_username: "unused".to_string(),
                ssh_key_path: PathBuf::from("unused"),
            },
            vm_result_path: temp.path().to_path_buf(),
            process: Some(child),
            // Model stale/reused PID state: Drop must trust only the owned Child.
            qemu_pid: Some(sentinel_pid),
            stderr_task: None,
            runtime_dir: None,
        };

        append_lifecycle_test_log_at(
            &log_path,
            &format!(
                "dropping VM with owned PID {qemu_pid} and unrelated cached PID {sentinel_pid}"
            ),
        );
        let drop_started = Instant::now();
        drop(vm);
        let drop_elapsed = drop_started.elapsed();

        assert!(
            drop_elapsed >= QEMU_DROP_SHUTDOWN_TIMEOUT,
            "Drop returned before the SIGTERM-resistant child required force-kill \
             ({drop_elapsed:?}); full output log: {} ({} bytes)",
            log_path.display(),
            fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0)
        );
        assert!(
            !process_entry_exists(qemu_pid),
            "Drop did not synchronously reap owned fake QEMU PID {qemu_pid}; full output log: {} ({} bytes)",
            log_path.display(),
            fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0)
        );
        assert!(
            sentinel.child_mut().try_wait().expect("inspect unrelated sentinel").is_none()
                && process_is_running(sentinel_pid),
            "Drop signaled unrelated cached PID {sentinel_pid}; full output log: {} ({} bytes)",
            log_path.display(),
            fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0)
        );
        qemu_cleanup.disarm();
        append_lifecycle_test_log_at(
            &log_path,
            &format!("Drop reaped owned PID {qemu_pid} and preserved unrelated PID {sentinel_pid}"),
        );
    }

    #[test]
    fn qemu_pid_selection_ignores_newer_unrelated_qemu_process() {
        let ps = "\
          101 qemu-system-x86_64 -drive file=/nix/store/owned-vm/disk.qcow2,if=virtio -netdev user,id=net0,hostfwd=tcp::41001-:22
          202 qemu-system-x86_64 -drive file=/nix/store/other-vm/disk.qcow2,if=virtio -netdev user,id=net0,hostfwd=tcp::41002-:22
          303 /usr/bin/other-process
        ";

        assert_eq!(
            owned_qemu_pids_from_ps(ps, &["/nix/store/owned-vm"], 41001),
            vec![101]
        );
    }

    #[test]
    fn qemu_pid_selection_requires_forwarded_ssh_port() {
        let ps = "\
          101 qemu-system-x86_64 -drive file=/nix/store/owned-vm/disk.qcow2,if=virtio -netdev user,id=net0,hostfwd=tcp::41001-:22
          202 qemu-system-x86_64 -drive file=/nix/store/owned-vm/disk.qcow2,if=virtio -netdev user,id=net0,hostfwd=tcp::41002-:22
        ";

        assert_eq!(
            owned_qemu_pids_from_ps(ps, &["/nix/store/owned-vm"], 41002),
            vec![202]
        );
        assert!(
            owned_qemu_pids_from_ps(ps, &["/nix/store/owned-vm"], 41003).is_empty(),
            "QEMU process ownership must include the forwarded SSH port"
        );
    }

    #[test]
    fn qemu_pid_selection_accepts_result_symlink_path() {
        let ps = "\
          101 /nix/store/qemu/bin/qemu-system-x86_64 -drive file=/workspace/crates/ah-harness-vm/result-test-ubuntu-exec/disk.qcow2,if=virtio -netdev user,id=net0,hostfwd=tcp::41335-:22 -daemonize
        ";

        assert_eq!(
            owned_qemu_pids_from_ps_for_paths(
                ps,
                &[
                    "/nix/store/b363qdyqviw53ylv4aaf60qa1qb1sp8v-ubuntu-2404-vm",
                    "/workspace/crates/ah-harness-vm/result-test-ubuntu-exec",
                ],
                41335,
            ),
            vec![101],
            "QEMU launched by the Nix run-vm script may keep the result symlink path in argv"
        );
    }

    #[test]
    fn qemu_pid_selection_accepts_qemu_netdev_followed_by_device_arg() {
        let ps = "\
          101 /nix/store/qemu/bin/qemu-system-x86_64 -drive file=/workspace/crates/ah-harness-vm/result-test-ubuntu-exec/disk.qcow2,if=virtio -netdev user,id=net0,hostfwd=tcp::41335-:22 -device virtio-net-pci,netdev=net0 -daemonize
        ";

        assert_eq!(
            owned_qemu_pids_from_ps_for_paths(
                ps,
                &["/workspace/crates/ah-harness-vm/result-test-ubuntu-exec"],
                41335,
            ),
            vec![101],
            "the hostfwd rule must still match when the next QEMU argument follows it"
        );
    }

    #[test]
    fn qemu_pid_selection_accepts_absolute_candidate_for_relative_result_path() {
        let ps = "\
          101 /nix/store/qemu/bin/qemu-system-x86_64 -drive file=/workspace/crates/ah-harness-vm/result-test-ubuntu-exec/disk.qcow2,if=virtio -netdev user,id=net0,hostfwd=tcp::41335-:22 -device virtio-net-pci,netdev=net0 -daemonize
        ";

        assert_eq!(
            owned_qemu_pids_from_ps_for_paths(
                ps,
                &[
                    "result-test-ubuntu-exec",
                    "/workspace/crates/ah-harness-vm/result-test-ubuntu-exec",
                ],
                41335,
            ),
            vec![101],
            "runtime process discovery needs the absolute symlink candidate when QEMU argv is absolute"
        );
    }

    #[test]
    fn qemu_pid_selection_matches_lifecycle_foreground_snapshot_argv() {
        let ps = "\
          1048686 /nix/store/qemu/bin/qemu-system-x86_64 -M pc -enable-kvm -cpu host -m 2048 -smp 2 -display none -snapshot -drive file=/workspace/crates/ah-harness-vm/result-test-ubuntu-lifecycle/disk.qcow2,if=virtio,format=qcow2,cache=writeback -drive file=/workspace/crates/ah-harness-vm/result-test-ubuntu-lifecycle/seed.iso,if=virtio,format=raw,media=cdrom,readonly=on -netdev user,id=net0,hostfwd=tcp::37553-:22 -device virtio-net-pci,netdev=net0
          1049999 /nix/store/qemu/bin/qemu-system-x86_64 -drive file=/workspace/crates/ah-harness-vm/result-test-ubuntu-lifecycle/disk.qcow2,if=virtio -netdev user,id=net0,hostfwd=tcp::37554-:22
        ";

        assert_eq!(
            owned_qemu_pids_from_ps_for_paths(
                ps,
                &["/workspace/crates/ah-harness-vm/result-test-ubuntu-lifecycle"],
                37553,
            ),
            vec![1048686],
            "foreground cleanup must find only the QEMU process for this VM result path and SSH port"
        );
    }

    #[test]
    fn qemu_startup_timeout_leaves_full_suite_headroom() {
        assert!(
            QEMU_STARTUP_TIMEOUT >= Duration::from_secs(180),
            "QEMU startup can be delayed by full-suite CPU and KVM contention; \
             the harness must wait long enough to observe the forwarding port \
             before failing"
        );
    }

    #[cfg(target_os = "linux")]
    fn make_ephemeral_vm_test_package(root: &Path) -> PathBuf {
        let package = root.join("package");
        fs::create_dir_all(package.join("bin")).expect("create package bin");
        fs::create_dir_all(package.join("ssh-key")).expect("create package key dir");
        fs::write(package.join("bin/run-vm"), "#!/bin/sh\nexit 0\n").expect("write launcher");
        fs::set_permissions(
            package.join("bin/run-vm"),
            fs::Permissions::from_mode(0o755),
        )
        .expect("chmod launcher");
        fs::write(package.join("seed.iso"), b"seed").expect("write seed");
        fs::write(package.join("ssh-key/id_ed25519"), b"private").expect("write key");
        fs::set_permissions(
            package.join("ssh-key/id_ed25519"),
            fs::Permissions::from_mode(0o444),
        )
        .expect("model read-only Nix-store key mode");
        fs::write(package.join("ssh-key/id_ed25519.pub"), b"public").expect("write pubkey");
        let output = std::process::Command::new("qemu-img")
            .args(["create", "-q", "-f", "qcow2"])
            .arg(package.join("disk.qcow2"))
            .arg("160G")
            .reliable_output()
            .expect("qemu-img creates test base");
        assert!(
            output.status.success(),
            "qemu-img base creation failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        package
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn ephemeral_vm_disk_is_sparse_bounded_and_owned() {
        let test_root = tempfile::tempdir().expect("test root");
        let package = make_ephemeral_vm_test_package(test_root.path());
        let runtime_root = test_root.path().join("runtime");
        fs::create_dir(&runtime_root).expect("runtime root");
        let unrelated = runtime_root.join("unrelated-state");
        fs::write(&unrelated, "preserve me\n").expect("unrelated runtime-root state");
        let log_path = test_root.path().join("ephemeral-sparse.log");

        let runtime = stage_ephemeral_vm_tree(
            &package,
            &runtime_root,
            "capacity-regression",
            320,
            Path::new("qemu-img"),
        )
        .expect("stage sparse runtime tree");
        let disk = runtime.path().join("disk.qcow2");
        let output = std::process::Command::new("qemu-img")
            .args(["info", "--output=json"])
            .arg(&disk)
            .reliable_output()
            .expect("inspect runtime overlay");
        fs::write(
            &log_path,
            format!(
                "status={:?}\nfile_len={}\n--- stdout ---\n{}\n--- stderr ---\n{}",
                output.status.code(),
                fs::metadata(&disk).map(|metadata| metadata.len()).unwrap_or(0),
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ),
        )
        .expect("write unique sparse-overlay log");
        assert!(
            output.status.success(),
            "qemu-img info failed; full log: {}",
            log_path.display()
        );
        let info: serde_json::Value =
            serde_json::from_slice(&output.stdout).expect("parse qemu-img JSON");
        assert_eq!(
            info["virtual-size"].as_u64(),
            Some(320 * 1024 * 1024 * 1024),
            "runtime virtual size must match the bounded workstation profile; full log: {}",
            log_path.display()
        );
        let base_disk = package.join("disk.qcow2");
        assert_eq!(
            info["full-backing-filename"].as_str(),
            Some(base_disk.to_str().expect("UTF-8 test path")),
            "runtime overlay must retain the immutable package disk as its backing layer; full log: {}",
            log_path.display()
        );
        assert!(
            info["actual-size"].as_u64().is_some_and(|size| size < 16 * 1024 * 1024),
            "qemu-img must report a physically sparse new overlay; full log: {}",
            log_path.display()
        );
        assert_eq!(
            fs::metadata(runtime.path().join("ssh-key/id_ed25519"))
                .expect("copied private-key metadata")
                .permissions()
                .mode()
                & 0o777,
            0o600,
            "the copied Nix-store key must satisfy OpenSSH's strict mode check; full log: {}",
            log_path.display()
        );
        let runtime_path = runtime.path().to_path_buf();
        drop(runtime);
        assert!(
            !runtime_path.exists(),
            "dropping the owner must reclaim the complete runtime tree; full log: {}",
            log_path.display()
        );
        assert_eq!(
            fs::read_to_string(&unrelated).expect("unrelated state survives cleanup"),
            "preserve me\n",
            "cleanup must remove only the owned per-run directory; full log: {}",
            log_path.display()
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn ephemeral_vm_preparation_failure_reclaims_partial_runtime_tree() {
        let test_root = tempfile::tempdir().expect("test root");
        let package = make_ephemeral_vm_test_package(test_root.path());
        let runtime_root = test_root.path().join("runtime");
        let failing_qemu_img = test_root.path().join("qemu-img-fail");
        let log_path = test_root.path().join("ephemeral-preparation-failure.log");
        fs::write(
            &failing_qemu_img,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> {}\nexit 23\n",
                shell_escape(&log_path.display().to_string())
            ),
        )
        .expect("write failing qemu-img");
        fs::set_permissions(&failing_qemu_img, fs::Permissions::from_mode(0o755))
            .expect("chmod failing qemu-img");

        let error = stage_ephemeral_vm_tree(
            &package,
            &runtime_root,
            "capacity-failure",
            320,
            &failing_qemu_img,
        )
        .expect_err("qemu-img failure must abort preparation");
        let residual_entries =
            fs::read_dir(&runtime_root).expect("runtime root remains inspectable").count();
        fs::OpenOptions::new()
            .append(true)
            .open(&log_path)
            .and_then(|mut log| writeln!(log, "error={error}\nresidual_entries={residual_entries}"))
            .expect("append failure result to unique log");
        assert!(
            matches!(error, VMError::RuntimeDiskPreparationFailed(_)),
            "preparation must preserve the qemu-img error; full log: {}",
            log_path.display()
        );
        assert_eq!(
            residual_entries,
            0,
            "partial runtime trees must be reclaimed after preparation failure; full log: {}",
            log_path.display()
        );
    }

    #[test]
    fn qemu_pid_selection_accepts_short_result_symlink_path() {
        let ps = "\
          101 qemu-system-x86_64 -drive file=/work/crates/ah-harness-vm/result-owned-vm/disk.qcow2,if=virtio -netdev user,id=net0,hostfwd=tcp::41001-:22
        ";

        assert_eq!(
            owned_qemu_pids_from_ps(
                ps,
                &["result-owned-vm", "/nix/store/canonical-owned-vm"],
                41001,
            ),
            vec![101]
        );
    }

    #[test]
    fn qemu_pid_selection_parses_host_forward_before_trailing_args() {
        let ps = "\
          101 qemu-system-x86_64 -drive file=/work/result-test-ubuntu-exec/disk.qcow2,if=virtio,format=qcow2 -netdev user,id=net0,hostfwd=tcp::41001-:22 -device virtio-net-pci,netdev=net0 -daemonize
        ";

        assert_eq!(
            owned_qemu_pids_from_ps(ps, &["result-test-ubuntu-exec"], 41001),
            vec![101]
        );
    }

    #[test]
    fn qemu_pid_selection_accepts_aarch64_qemu_binary() {
        let ps = "\
          101 qemu-system-aarch64 -drive file=/nix/store/owned-vm/disk.qcow2,if=virtio -netdev user,id=net0,hostfwd=tcp::41001-:22
        ";

        assert_eq!(
            owned_qemu_pids_from_ps(ps, &["/nix/store/owned-vm"], 41001),
            vec![101]
        );
    }
}
