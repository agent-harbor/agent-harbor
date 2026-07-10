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

#![forbid(unsafe_code)]
#![deny(missing_docs)]

#[cfg(not(windows))]
pub mod darwin;
pub mod test_isolation;
pub mod windows;

// Re-export EnrollmentRecord for convenience in tests
pub use ah_followerd::EnrollmentRecord;

// Re-export the test-isolation surface for the `ah-harness-vm` binary
// + downstream `just test-in-vm` consumers (M35 + M36).
pub use test_isolation::{
    HostFsExposure, ResourceCaps, TestIsolationConfig, TestIsolationError, TestIsolationOutcome,
    TestIsolationPlan, TestIsolationStage, TestRunSummary, VmLifecycleHooks,
};

use anyhow::{Context, Result};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::TcpStream;
use tokio::process::{Child, Command};
use tokio::time::{sleep, timeout};
use tracing::{debug, info, warn};

const QEMU_START_PORT_RETRY_ATTEMPTS: usize = 5;
const QEMU_DAEMONIZE_TIMEOUT: Duration = Duration::from_secs(180);
const QEMU_DAEMONIZE_TIMEOUT_CLEANUP_GRACE: Duration = Duration::from_secs(10);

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
/// - Process is started with daemonization flag
/// - PID is tracked for graceful shutdown
/// - Orphan detection verifies no QEMU processes remain after stop
pub struct VMInstance {
    /// Configuration for this VM instance.
    config: VMConfig,

    /// Path to the Nix build result (typically "./result" symlink).
    vm_result_path: PathBuf,

    /// The QEMU process handle, if the VM is running.
    /// This is set by `start()` and cleared by `stop()`.
    process: Option<Child>,

    /// PID of the QEMU process for manual termination if needed.
    /// The daemonized QEMU process may not be the direct child, so we track
    /// the PID separately by parsing ps output.
    qemu_pid: Option<i32>,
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
            .output()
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
        })
    }

    /// Start the VM.
    ///
    /// This method launches the QEMU process using the run-vm script from the Nix
    /// build result. The VM is started with the `-daemonize` flag, which causes
    /// QEMU to fork into the background after initialization.
    ///
    /// # Process Management
    ///
    /// The daemonization means:
    /// - The initial QEMU process exits immediately after forking
    /// - The actual VM runs as a separate daemon process
    /// - We need to find the QEMU PID by name after starting
    ///
    /// # Errors
    ///
    /// Returns `VMError::StartFailed` if:
    /// - The run-vm script is not found
    /// - QEMU fails to start
    /// - We cannot find the QEMU process after daemonization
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
        // Start the QEMU process with daemonization.
        // The -daemonize flag causes QEMU to fork and run in the background.
        // We capture stdout/stderr for debugging purposes.
        let mut child = Command::new(run_vm_script)
            .arg("-daemonize")
            .env("AH_VM_SSH_PORT", self.config.ssh_port.to_string())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("Failed to spawn QEMU process")?;

        // Wait for the initial process to exit (it forks and daemonizes).
        // This should happen quickly (within a few seconds).
        let status = match timeout(QEMU_DAEMONIZE_TIMEOUT, child.wait()).await {
            Ok(wait_result) => wait_result.context("Failed to wait for QEMU process")?,
            Err(_elapsed) => {
                let cleanup = self.cleanup_after_daemonize_timeout(&mut child).await;
                return Err(VMError::StartFailed(format!(
                    "Timeout waiting for QEMU to daemonize after {:?}; {}",
                    QEMU_DAEMONIZE_TIMEOUT, cleanup
                )));
            }
        };

        if !status.success() {
            // Read stderr to get error details.
            let stderr = if let Some(mut stderr_stream) = child.stderr.take() {
                let mut reader = BufReader::new(&mut stderr_stream);
                let mut error_output = String::new();
                while let Ok(line) = reader.read_line(&mut error_output).await {
                    if line == 0 {
                        break;
                    }
                }
                error_output
            } else {
                "No stderr available".to_string()
            };

            return Err(VMError::StartFailed(format!(
                "QEMU process exited with status {}: {}",
                status, stderr
            )));
        }

        info!("QEMU process daemonized, searching for VM process");

        // After daemonization, find the actual QEMU process. QEMU can return
        // from the short-lived launcher before the daemonized process has a
        // stable command line visible in `ps`, especially immediately after a
        // failed host-forward retry, so poll briefly before declaring failure.
        let qemu_pid = self.find_qemu_process_with_retry(Duration::from_secs(10)).await?;
        self.qemu_pid = Some(qemu_pid);

        info!(
            "VM {} started successfully with PID {}",
            self.config.name, qemu_pid
        );

        // Store a placeholder for the process (the daemonized process is not tracked
        // directly as a Child, but we keep this field for consistency).
        // In practice, we'll use qemu_pid for termination.
        // Set process to Some to indicate the VM is running.
        self.process = Some(child);

        Ok(())
    }

    async fn cleanup_after_daemonize_timeout(&self, child: &mut Child) -> String {
        let mut cleanup_notes = Vec::new();

        if let Ok(qemu_pid) = self.find_qemu_process().await {
            match self.terminate_qemu_pid(qemu_pid, QEMU_DAEMONIZE_TIMEOUT_CLEANUP_GRACE).await {
                Ok(()) => cleanup_notes.push(format!(
                    "terminated matching daemonized QEMU process {qemu_pid}"
                )),
                Err(err) => cleanup_notes.push(format!(
                    "failed to terminate matching daemonized QEMU process {qemu_pid}: {err}"
                )),
            }
        } else {
            cleanup_notes.push(format!(
                "no matching daemonized QEMU process found for result path {} and SSH port {}",
                self.vm_result_path.display(),
                self.config.ssh_port
            ));
        }

        match child.start_kill() {
            Ok(()) => cleanup_notes.push("signaled the QEMU launcher process".to_string()),
            Err(err) if err.kind() == std::io::ErrorKind::InvalidInput => {
                cleanup_notes.push("QEMU launcher process had already exited".to_string());
            }
            Err(err) => {
                cleanup_notes.push(format!("failed to signal the QEMU launcher process: {err}"))
            }
        }

        cleanup_notes.join("; ")
    }

    async fn find_qemu_process_with_retry(&self, wait: Duration) -> Result<i32, VMError> {
        let started = Instant::now();

        loop {
            match self.find_qemu_process().await {
                Ok(pid) => return Ok(pid),
                Err(err) => {
                    if started.elapsed() >= wait {
                        return Err(err);
                    }
                    sleep(Duration::from_millis(250)).await;
                }
            }
        }
    }

    /// Find the QEMU process PID owned by this VM instance.
    ///
    /// This method searches process command lines for both this VM's Nix build
    /// result path and its forwarded SSH port. Matching only the newest global
    /// QEMU process is unsafe when multiple VM sessions run concurrently.
    ///
    /// # Errors
    /// Returns `VMError::StartFailed` if no matching QEMU process is found.
    async fn find_qemu_process(&self) -> Result<i32, VMError> {
        let vm_result_paths = vm_result_path_candidates(&self.vm_result_path);
        let vm_result_path_refs = vm_result_paths.iter().map(String::as_str).collect::<Vec<_>>();
        let output = Command::new("ps")
            .args(["-eo", "pid=,args="])
            .output()
            .await
            .context("Failed to run ps")?;

        if !output.status.success() {
            return Err(VMError::StartFailed(
                "Could not inspect QEMU processes (ps returned an error)".to_string(),
            ));
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        let pids = owned_qemu_pids_from_ps(&stdout, &vm_result_path_refs, self.config.ssh_port);
        if pids.is_empty() {
            return Err(VMError::StartFailed(format!(
                "No QEMU process found for VM result candidates {:?} and forwarded SSH port {} after daemonization",
                vm_result_paths, self.config.ssh_port
            )));
        }

        if pids.len() > 1 {
            warn!(
                vm = %self.config.name,
                vm_result_candidates = ?vm_result_paths,
                ssh_port = self.config.ssh_port,
                pids = ?pids,
                "multiple matching QEMU processes found; using newest matching PID"
            );
        }

        // `ps` returns processes in PID order on the target platforms we use; the
        // highest matching PID is the newest among processes owned by this VM.
        Ok(*pids.last().unwrap())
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

        // Check if VM is running.
        if self.process.is_none() && self.qemu_pid.is_none() {
            warn!("VM {} is not running", self.config.name);
            return Err(VMError::ProcessNotRunning);
        }

        // Get the PID to terminate.
        let pid = self.qemu_pid.ok_or(VMError::ProcessNotRunning)?;

        info!("Terminating QEMU process with PID {}", pid);

        self.terminate_qemu_pid(pid, Duration::from_secs(10)).await?;

        // Clear the process state.
        self.process = None;
        self.qemu_pid = None;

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

    async fn terminate_qemu_pid(
        &self,
        pid: i32,
        shutdown_timeout: Duration,
    ) -> Result<(), VMError> {
        // SIGTERM allows the process to clean up resources before exiting.
        // See: https://www.gnu.org/software/libc/manual/html_node/Termination-Signals.html
        if let Err(e) = send_sigterm(pid) {
            warn!("Failed to send SIGTERM to PID {}: {}", pid, e);
            // Process might have already exited, which is fine.
            // We'll verify below.
        }

        let start = std::time::Instant::now();

        loop {
            if !self.is_process_running(pid).await {
                info!("QEMU process {} has exited", pid);
                return Ok(());
            }

            if start.elapsed() >= shutdown_timeout {
                warn!(
                    "QEMU process {} did not exit after SIGTERM, sending SIGKILL",
                    pid
                );

                if let Err(e) = send_sigkill(pid) {
                    return Err(VMError::StopFailed(format!(
                        "Failed to send SIGKILL to PID {}: {}",
                        pid, e
                    )));
                }

                sleep(Duration::from_secs(1)).await;

                if self.is_process_running(pid).await {
                    return Err(VMError::StopFailed(format!(
                        "QEMU process {} is still running after SIGKILL",
                        pid
                    )));
                }

                return Ok(());
            }

            sleep(Duration::from_millis(500)).await;
        }
    }

    /// Check if a process with the given PID is running.
    async fn is_process_running(&self, pid: i32) -> bool {
        // Use kill with signal 0 to check if process exists.
        // Signal 0 doesn't actually send a signal, but performs error checking.
        // See: https://man7.org/linux/man-pages/man2/kill.2.html
        process_exists(pid)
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
        if let Some(pid) = self.qemu_pid {
            warn!(
                "VMInstance for {} dropped while running, terminating process {}",
                self.config.name, pid
            );

            // We can't use async in Drop, so we use blocking kill.
            // This is a best-effort cleanup - if it fails, the process will
            // remain as an orphan, which should be caught by test verification.
            let _ = send_sigterm(pid);

            // Wait a moment for graceful shutdown.
            std::thread::sleep(Duration::from_secs(2));

            // Force kill if still running.
            let _ = send_sigkill(pid);
        }
    }
}

fn qemu_start_failed_due_to_hostfwd_port_conflict(message: &str) -> bool {
    message.contains("hostfwd=") && message.contains("Could not set up host forwarding rule")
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
fn send_sigterm(pid: i32) -> std::result::Result<(), String> {
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(pid),
        nix::sys::signal::Signal::SIGTERM,
    )
    .map_err(|e| e.to_string())
}

#[cfg(windows)]
fn send_sigterm(pid: i32) -> std::result::Result<(), String> {
    let status = std::process::Command::new("taskkill")
        .args(["/PID", &pid.to_string()])
        .status()
        .map_err(|e| e.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("taskkill /PID {} failed with {}", pid, status))
    }
}

#[cfg(unix)]
fn send_sigkill(pid: i32) -> std::result::Result<(), String> {
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(pid),
        nix::sys::signal::Signal::SIGKILL,
    )
    .map_err(|e| e.to_string())
}

#[cfg(windows)]
fn send_sigkill(pid: i32) -> std::result::Result<(), String> {
    let status = std::process::Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/F"])
        .status()
        .map_err(|e| e.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("taskkill /PID {} /F failed with {}", pid, status))
    }
}

#[cfg(unix)]
fn process_exists(pid: i32) -> bool {
    nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok()
}

#[cfg(windows)]
fn process_exists(pid: i32) -> bool {
    std::process::Command::new("tasklist")
        .args(["/FI", &format!("PID eq {}", pid)])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .is_some_and(|s| s.contains(&pid.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn qemu_pid_selection_matches_lifecycle_daemonized_snapshot_argv() {
        let ps = "\
          1048686 /nix/store/qemu/bin/qemu-system-x86_64 -M pc -enable-kvm -cpu host -m 2048 -smp 2 -display none -snapshot -drive file=/workspace/crates/ah-harness-vm/result-test-ubuntu-lifecycle/disk.qcow2,if=virtio,format=qcow2,cache=writeback -drive file=/workspace/crates/ah-harness-vm/result-test-ubuntu-lifecycle/seed.iso,if=virtio,format=raw,media=cdrom,readonly=on -netdev user,id=net0,hostfwd=tcp::37553-:22 -device virtio-net-pci,netdev=net0 -daemonize
          1049999 /nix/store/qemu/bin/qemu-system-x86_64 -drive file=/workspace/crates/ah-harness-vm/result-test-ubuntu-lifecycle/disk.qcow2,if=virtio -netdev user,id=net0,hostfwd=tcp::37554-:22 -daemonize
        ";

        assert_eq!(
            owned_qemu_pids_from_ps_for_paths(
                ps,
                &["/workspace/crates/ah-harness-vm/result-test-ubuntu-lifecycle"],
                37553,
            ),
            vec![1048686],
            "daemonize-timeout cleanup must find only the QEMU process for this VM result path and SSH port"
        );
    }

    #[test]
    fn qemu_daemonize_timeout_leaves_full_suite_headroom() {
        assert!(
            QEMU_DAEMONIZE_TIMEOUT >= Duration::from_secs(180),
            "QEMU daemonization can be delayed by full-suite CPU and KVM \
             contention; the harness must wait long enough to observe startup \
             before failing"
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
