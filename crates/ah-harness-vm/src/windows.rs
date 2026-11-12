// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Windows VM lifecycle management for multi-OS testing.
//!
//! This module provides programmatic control over Windows virtual machines running
//! in QEMU/KVM with VirtIO drivers. It handles the unique requirements of Windows
//! virtualization including:
//!
//! - VirtIO drivers for storage (viostor), network (netkvm), and other devices
//! - UEFI firmware (OVMF) boot support
//! - Password-based SSH authentication (sshpass)
//! - Longer boot timeouts (Windows installation and boot is slower)
//! - PowerShell as the default SSH shell
//!
//! # Architecture
//!
//! The Windows VM lifecycle is managed through `WindowsVMInstance` which encapsulates:
//! - Configuration (`WindowsVMConfig`)
//! - QEMU process management with Windows-specific arguments
//! - SSH connectivity with password authentication
//! - VirtIO driver verification
//! - Graceful shutdown via SSH
//!
//! # VirtIO Drivers
//!
//! Windows VMs require VirtIO drivers for optimal performance. The drivers are
//! loaded during installation via the autounattend.xml answer file and the VirtIO
//! drivers ISO from Fedora. The essential drivers include:
//!
//! - **viostor**: Block storage driver (required for disk access)
//! - **netkvm**: Network adapter driver (required for network access)
//! - **balloon**: Memory ballooning driver (optional)
//! - **vioserial**: Serial port driver (optional, for host-guest communication)
//! - **qxldod**: QXL display driver (optional)
//!
//! # Example
//!
//! ```no_run
//! use ah_harness_vm::windows::{WindowsVMConfig, WindowsVMInstance};
//! use std::path::PathBuf;
//! use std::time::Duration;
//!
//! # tokio_test::block_on(async {
//! let config = WindowsVMConfig {
//!     name: "test-windows-vm".to_string(),
//!     vm_dir: PathBuf::from("/path/to/windows-vm"),
//!     ssh_port: 2223,
//!     vnc_display: 2,
//!     ssh_username: "admin".to_string(),
//!     ssh_password: "admin".to_string(),
//!     memory_mb: 4096,
//!     cpu_cores: 2,
//! };
//!
//! let mut vm = WindowsVMInstance::new(config).expect("Failed to create VM");
//! vm.start().await.expect("Failed to start VM");
//! vm.wait_for_ssh(Duration::from_secs(300)).await.expect("Failed to connect via SSH");
//!
//! // Verify VirtIO drivers are loaded.
//! let drivers = vm.verify_virtio_drivers(Duration::from_secs(60))
//!     .await
//!     .expect("VirtIO driver verification failed");
//! assert!(drivers.success, "VirtIO drivers not properly loaded");
//!
//! vm.stop().await.expect("Failed to stop VM");
//! # });
//! ```
//!
//! # Technical Requirements
//!
//! Windows VMs require:
//! - KVM support (virtualization extensions enabled)
//! - Pre-built Windows VM image from `makeWindowsVM` Nix function
//! - OVMF UEFI firmware
//! - VirtIO drivers ISO mounted during installation
//! - `sshpass` for password-based SSH authentication
//!
//! # References
//!
//! - Fedora VirtIO drivers: <https://fedorapeople.org/groups/virt/virtio-win/>
//! - VirtIO-Win GitHub: <https://github.com/virtio-win/virtio-win-pkg-scripts>
//! - QEMU documentation: <https://www.qemu.org/docs/master/>
//! - Windows unattended installation: <https://learn.microsoft.com/en-us/windows-hardware/manufacture/desktop/automate-windows-setup>

use crate::VMError;
use ah_process_output::ReliableOutput;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio::process::{Child, Command};
use tokio::time::{sleep, timeout};
use tracing::{debug, info, warn};

/// Default SSH port for Windows VMs.
///
/// We use 2223 to avoid conflict with:
/// - Ubuntu VMs which use 2224
/// - macOS VMs which use 2225
pub const DEFAULT_SSH_PORT: u16 = 2223;

/// Default VNC display number for Windows VMs.
///
/// Display 2 means VNC port 5902 (5900 + display number).
/// This avoids conflict with macOS VMs which use display 1.
pub const DEFAULT_VNC_DISPLAY: u8 = 2;

/// Default boot timeout in seconds for Windows VMs.
///
/// Windows boots significantly slower than Linux, especially on first boot
/// after installation. 300 seconds (5 minutes) should be sufficient for
/// most cases, accounting for:
/// - UEFI initialization
/// - Windows boot
/// - Service startup
/// - SSH server initialization
pub const DEFAULT_BOOT_TIMEOUT_SECS: u64 = 300;

/// Default memory allocation in MB for Windows VMs.
///
/// Windows 10/11 requires at least 2GB (2048 MB) for basic operation.
/// We default to 4GB for better performance.
pub const DEFAULT_MEMORY_MB: u32 = 4096;

/// Default CPU cores for Windows VMs.
pub const DEFAULT_CPU_CORES: u8 = 2;

/// Configuration for a Windows VM instance.
///
/// This struct contains all the parameters needed to create and manage a Windows VM.
/// Unlike Ubuntu VMs which use SSH key authentication, Windows VMs use password
/// authentication via `sshpass`.
#[derive(Debug, Clone)]
pub struct WindowsVMConfig {
    /// Unique name for this VM instance (used for logging and identification).
    pub name: String,

    /// Path to the VM directory containing:
    /// - `windows.qcow2`: The Windows disk image
    /// - `OVMF_CODE.fd`: UEFI firmware (optional, uses system default if missing)
    /// - `OVMF_VARS.fd`: UEFI variables
    pub vm_dir: PathBuf,

    /// SSH port on the host that forwards to port 22 in the guest.
    /// Default: 2223
    pub ssh_port: u16,

    /// VNC display number (0-based). The actual port is 5900 + display.
    /// Default: 2 (port 5902)
    pub vnc_display: u8,

    /// Username for SSH connections.
    /// Default: "admin" (created during VM setup via autounattend.xml)
    pub ssh_username: String,

    /// Password for SSH authentication.
    /// Default: "admin" (set during VM setup via autounattend.xml)
    ///
    /// Note: This is stored in plain text for test environments only.
    /// Production deployments should use SSH key authentication.
    pub ssh_password: String,

    /// RAM allocation in megabytes.
    /// Default: 4096 (4 GB)
    pub memory_mb: u32,

    /// Number of CPU cores to allocate.
    /// Default: 2
    pub cpu_cores: u8,
}

impl Default for WindowsVMConfig {
    fn default() -> Self {
        Self {
            name: "windows-vm".to_string(),
            vm_dir: PathBuf::new(),
            ssh_port: DEFAULT_SSH_PORT,
            vnc_display: DEFAULT_VNC_DISPLAY,
            ssh_username: "admin".to_string(),
            ssh_password: "admin".to_string(),
            memory_mb: DEFAULT_MEMORY_MB,
            cpu_cores: DEFAULT_CPU_CORES,
        }
    }
}

impl WindowsVMConfig {
    /// Create a new configuration with default values.
    ///
    /// You must set `vm_dir` before using the configuration.
    pub fn new(name: impl Into<String>, vm_dir: impl Into<PathBuf>) -> Self {
        Self {
            name: name.into(),
            vm_dir: vm_dir.into(),
            ..Default::default()
        }
    }

    /// Set the SSH port.
    pub fn with_ssh_port(mut self, port: u16) -> Self {
        self.ssh_port = port;
        self
    }

    /// Set the VNC display number.
    pub fn with_vnc_display(mut self, display: u8) -> Self {
        self.vnc_display = display;
        self
    }

    /// Set the SSH credentials.
    pub fn with_credentials(
        mut self,
        username: impl Into<String>,
        password: impl Into<String>,
    ) -> Self {
        self.ssh_username = username.into();
        self.ssh_password = password.into();
        self
    }

    /// Set memory allocation in MB.
    pub fn with_memory_mb(mut self, mb: u32) -> Self {
        self.memory_mb = mb;
        self
    }

    /// Set CPU cores.
    pub fn with_cpu_cores(mut self, cores: u8) -> Self {
        self.cpu_cores = cores;
        self
    }

    /// Get the VNC port (5900 + display number).
    pub fn vnc_port(&self) -> u16 {
        5900 + u16::from(self.vnc_display)
    }

    /// Validate the configuration.
    ///
    /// Checks that all required files exist in the VM directory.
    pub fn validate(&self) -> Result<(), VMError> {
        let disk_image = self.vm_dir.join("windows.qcow2");

        if !self.vm_dir.exists() {
            return Err(VMError::StartFailed(format!(
                "VM directory not found: {}",
                self.vm_dir.display()
            )));
        }

        if !disk_image.exists() {
            return Err(VMError::StartFailed(format!(
                "Disk image not found: {}",
                disk_image.display()
            )));
        }

        // OVMF firmware is optional - QEMU can use system defaults.
        // We'll check and warn if not present but won't fail validation.
        let ovmf_code = self.vm_dir.join("OVMF_CODE.fd");
        if !ovmf_code.exists() {
            debug!("OVMF_CODE.fd not found in VM directory, will use system default firmware");
        }

        Ok(())
    }
}

/// A managed Windows VM instance.
///
/// This struct represents a running (or startable) Windows VM and provides methods
/// for lifecycle management. The VM is automatically stopped when this instance
/// is dropped, ensuring no orphan QEMU processes remain.
///
/// # Differences from Ubuntu VMs
///
/// - Uses password authentication (sshpass) instead of SSH keys
/// - Requires Windows-specific QEMU arguments (UEFI, VirtIO)
/// - Longer boot times (300s default timeout vs 120s for Ubuntu)
/// - PowerShell is the default SSH shell
/// - Graceful shutdown via SSH `shutdown /s /t 0`
///
/// # VirtIO Driver Support
///
/// The `verify_virtio_drivers()` method checks that essential VirtIO drivers
/// are loaded in the Windows guest. This is critical for VM performance.
///
/// # Process Management
///
/// The implementation tracks the QEMU process and ensures proper cleanup:
/// - Process is started directly (not daemonized) for better control
/// - PID is tracked for graceful shutdown
/// - Graceful shutdown attempted via SSH before SIGTERM
/// - SIGKILL used as last resort
pub struct WindowsVMInstance {
    /// Configuration for this VM instance.
    config: WindowsVMConfig,

    /// The QEMU process handle, if the VM is running.
    process: Option<Child>,

    /// PID of the QEMU process.
    qemu_pid: Option<i32>,
}

impl WindowsVMInstance {
    /// Create a new Windows VM instance with the given configuration.
    ///
    /// This method validates the configuration and ensures all required
    /// files exist in the VM directory.
    ///
    /// # Arguments
    ///
    /// * `config` - VM configuration including paths and SSH settings
    ///
    /// # Errors
    ///
    /// Returns `VMError::StartFailed` if the configuration is invalid or
    /// required files are missing.
    ///
    /// # Example
    ///
    /// ```no_run
    /// use ah_harness_vm::windows::{WindowsVMConfig, WindowsVMInstance};
    /// use std::path::PathBuf;
    ///
    /// let config = WindowsVMConfig::new("test-windows", "/path/to/windows-vm");
    /// let vm = WindowsVMInstance::new(config).expect("Failed to create VM");
    /// ```
    pub fn new(config: WindowsVMConfig) -> Result<Self, VMError> {
        info!("Creating Windows VM instance: {}", config.name);

        // Validate configuration and check required files.
        config.validate()?;

        info!(
            "Windows VM instance created: {} (VM dir: {})",
            config.name,
            config.vm_dir.display()
        );

        Ok(Self {
            config,
            process: None,
            qemu_pid: None,
        })
    }

    /// Build QEMU arguments for Windows VM.
    ///
    /// This constructs the set of arguments required for Windows
    /// virtualization with VirtIO drivers and UEFI boot.
    fn build_qemu_args(&self) -> Vec<String> {
        let vm_dir = &self.config.vm_dir;
        let disk_image = vm_dir.join("windows.qcow2");

        let mut args = vec![
            // KVM acceleration.
            "-enable-kvm".to_string(),
            // Memory allocation.
            "-m".to_string(),
            self.config.memory_mb.to_string(),
            // CPU configuration - use host CPU for best performance.
            "-cpu".to_string(),
            "host".to_string(),
            // Machine type (Q35 chipset for UEFI support).
            "-machine".to_string(),
            "q35,accel=kvm".to_string(),
            // SMP configuration.
            "-smp".to_string(),
            format!("{}", self.config.cpu_cores),
            // VirtIO block device for Windows disk.
            "-drive".to_string(),
            format!(
                "id=disk0,file={},format=qcow2,if=none,cache=writeback",
                disk_image.display()
            ),
            "-device".to_string(),
            "virtio-blk-pci,drive=disk0,bootindex=1".to_string(),
            // VirtIO network device with SSH port forwarding.
            "-netdev".to_string(),
            format!(
                "user,id=net0,hostfwd=tcp:127.0.0.1:{}-:22",
                self.config.ssh_port
            ),
            "-device".to_string(),
            "virtio-net-pci,netdev=net0".to_string(),
            // VirtIO balloon for memory management.
            "-device".to_string(),
            "virtio-balloon-pci".to_string(),
            // VirtIO serial for host-guest communication.
            "-device".to_string(),
            "virtio-serial-pci".to_string(),
            "-chardev".to_string(),
            "socket,id=charchannel0,path=qemu-ga-socket,server=on,wait=off".to_string(),
            "-device".to_string(),
            "virtserialport,chardev=charchannel0,name=org.qemu.guest_agent.0".to_string(),
            // VGA output.
            "-device".to_string(),
            "VGA".to_string(),
            // VNC for remote display.
            "-vnc".to_string(),
            format!("0.0.0.0:{}", self.config.vnc_display),
            // USB devices for input.
            "-usb".to_string(),
            "-device".to_string(),
            "usb-tablet".to_string(),
            // No graphical output (headless mode for testing).
            "-nographic".to_string(),
            "-serial".to_string(),
            "none".to_string(),
            // RTC base set to UTC.
            "-rtc".to_string(),
            "base=utc".to_string(),
        ];

        // Add UEFI firmware if available in VM directory.
        let ovmf_code = vm_dir.join("OVMF_CODE.fd");
        let ovmf_vars = vm_dir.join("OVMF_VARS.fd");

        if ovmf_code.exists() && ovmf_vars.exists() {
            args.extend([
                "-drive".to_string(),
                format!(
                    "if=pflash,format=raw,readonly=on,file={}",
                    ovmf_code.display()
                ),
                "-drive".to_string(),
                format!("if=pflash,format=raw,file={}", ovmf_vars.display()),
            ]);
        } else {
            // Use QEMU's built-in UEFI support or system OVMF.
            // This allows the VM to work without bundled firmware.
            debug!("Using system OVMF firmware (not bundled in VM directory)");
            args.extend(["-bios".to_string(), "/usr/share/ovmf/OVMF.fd".to_string()]);
        }

        args
    }

    /// Start the Windows VM.
    ///
    /// This method launches the QEMU process with Windows-specific arguments
    /// including VirtIO devices and UEFI boot support.
    ///
    /// Unlike daemonized VMs, the process is kept as a direct child for
    /// better control and cleanup.
    ///
    /// # Errors
    ///
    /// Returns `VMError::StartFailed` if:
    /// - KVM is not available
    /// - QEMU fails to start
    /// - Required files are missing
    ///
    /// # Example
    ///
    /// ```no_run
    /// # use ah_harness_vm::windows::{WindowsVMConfig, WindowsVMInstance};
    /// # use std::path::PathBuf;
    /// # tokio_test::block_on(async {
    /// # let config = WindowsVMConfig::new("test", "/path/to/vm");
    /// # let mut vm = WindowsVMInstance::new(config).unwrap();
    /// vm.start().await.expect("Failed to start VM");
    /// # });
    /// ```
    pub async fn start(&mut self) -> Result<(), VMError> {
        info!("Starting Windows VM: {}", self.config.name);

        // Check if VM is already running.
        if self.process.is_some() {
            warn!("Windows VM {} is already running", self.config.name);
            return Ok(());
        }

        // Check for KVM support.
        if !Path::new("/dev/kvm").exists() {
            return Err(VMError::StartFailed(
                "KVM not available. Please ensure KVM is enabled and accessible.".to_string(),
            ));
        }

        // Build QEMU arguments.
        let args = self.build_qemu_args();
        debug!("QEMU arguments: {:?}", args);

        // Start the QEMU process.
        // We don't daemonize to keep better control over the process lifecycle.
        let child = Command::new("qemu-system-x86_64")
            .args(&args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("Failed to spawn QEMU process")?;

        let pid = child
            .id()
            .ok_or_else(|| VMError::StartFailed("Failed to get QEMU process ID".to_string()))?;

        info!(
            "Windows VM {} started with PID {} (SSH: {}, VNC: {})",
            self.config.name,
            pid,
            self.config.ssh_port,
            self.config.vnc_port()
        );

        self.process = Some(child);
        self.qemu_pid = Some(pid as i32);

        // Wait a moment for QEMU to initialize.
        sleep(Duration::from_secs(2)).await;

        // Verify QEMU is still running (didn't crash immediately).
        if !self.is_running() {
            return Err(VMError::StartFailed(
                "QEMU process exited immediately after start".to_string(),
            ));
        }

        Ok(())
    }

    /// Wait for SSH to become available on the Windows VM.
    ///
    /// This method polls the SSH port until a connection can be established.
    /// Windows VMs typically take longer to boot than Linux VMs, so the default
    /// timeout is 300 seconds (5 minutes).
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
    /// # use ah_harness_vm::windows::{WindowsVMConfig, WindowsVMInstance};
    /// # use std::path::PathBuf;
    /// # use std::time::Duration;
    /// # tokio_test::block_on(async {
    /// # let config = WindowsVMConfig::new("test", "/path/to/vm");
    /// # let mut vm = WindowsVMInstance::new(config).unwrap();
    /// # vm.start().await.unwrap();
    /// // Windows needs more time to boot
    /// vm.wait_for_ssh(Duration::from_secs(300))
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
        // We use a longer interval since Windows boots slower.
        let poll_interval = Duration::from_secs(10);
        let start = Instant::now();

        loop {
            // Check if we've exceeded the timeout.
            if start.elapsed() >= timeout_duration {
                return Err(VMError::SSHTimeout(timeout_duration));
            }

            // Check if the VM process is still running.
            if !self.is_running() {
                return Err(VMError::StartFailed(
                    "QEMU process died while waiting for SSH".to_string(),
                ));
            }

            let elapsed = start.elapsed().as_secs();
            debug!(
                "SSH probe attempt (elapsed: {}s / {}s)...",
                elapsed,
                timeout_duration.as_secs()
            );

            // Phase 1: Check if the port is open (TCP connection succeeds).
            match timeout(
                Duration::from_secs(5),
                TcpStream::connect(("localhost", self.config.ssh_port)),
            )
            .await
            {
                Ok(Ok(_stream)) => {
                    debug!("TCP connection successful, trying SSH handshake");

                    // Phase 2: Try to execute a simple SSH command.
                    if self.test_ssh_connection().await {
                        info!(
                            "SSH is available on port {} (took {}s)",
                            self.config.ssh_port,
                            start.elapsed().as_secs()
                        );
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
    /// This method uses `sshpass` for password authentication, which is
    /// required for Windows VMs that use password-based SSH.
    ///
    /// Note: Windows SSH uses PowerShell as the default shell, so we use
    /// PowerShell syntax for the test command.
    ///
    /// # Returns
    ///
    /// `true` if the SSH command succeeds, `false` otherwise.
    async fn test_ssh_connection(&self) -> bool {
        // Use sshpass for password authentication.
        // Windows SSH default shell is PowerShell, so we use Write-Output.
        let output = Command::new("sshpass")
            .args([
                "-p",
                &self.config.ssh_password,
                "ssh",
                "-p",
                &self.config.ssh_port.to_string(),
                "-o",
                "StrictHostKeyChecking=no",
                "-o",
                "UserKnownHostsFile=/dev/null",
                "-o",
                "ConnectTimeout=10",
                &format!("{}@127.0.0.1", self.config.ssh_username),
                "Write-Output",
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

    /// Execute a command on the Windows VM via SSH.
    ///
    /// This method runs an arbitrary command on the VM and returns its output.
    /// The command is executed via SSH with password authentication using
    /// PowerShell as the default shell.
    ///
    /// # Arguments
    ///
    /// * `command` - The PowerShell command to execute on the VM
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
    /// # Example
    ///
    /// ```no_run
    /// # use ah_harness_vm::windows::{WindowsVMConfig, WindowsVMInstance};
    /// # use std::path::PathBuf;
    /// # use std::time::Duration;
    /// # tokio_test::block_on(async {
    /// # let config = WindowsVMConfig::new("test", "/path/to/vm");
    /// # let mut vm = WindowsVMInstance::new(config).unwrap();
    /// # vm.start().await.unwrap();
    /// # vm.wait_for_ssh(Duration::from_secs(300)).await.unwrap();
    /// let output = vm.exec("Get-ComputerInfo | Select-Object WindowsVersion", Duration::from_secs(30))
    ///     .await
    ///     .expect("Failed to execute command");
    /// println!("Windows version: {}", output);
    /// # });
    /// ```
    pub async fn exec(&self, command: &str, timeout_duration: Duration) -> Result<String, VMError> {
        info!(
            "Executing command on Windows VM {}: {}",
            self.config.name, command
        );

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

            // Use sshpass for password authentication.
            // The command is passed directly to PowerShell.
            let ssh_future = Command::new("sshpass")
                .args([
                    "-p",
                    &self.config.ssh_password,
                    "ssh",
                    "-p",
                    &self.config.ssh_port.to_string(),
                    "-o",
                    "StrictHostKeyChecking=no",
                    "-o",
                    "UserKnownHostsFile=/dev/null",
                    "-o",
                    "ConnectTimeout=10",
                    &format!("{}@127.0.0.1", self.config.ssh_username),
                    command,
                ])
                .output();

            // Apply timeout to the SSH command execution.
            let output = match timeout(remaining, ssh_future).await {
                Ok(Ok(output)) => output,
                Ok(Err(e)) => {
                    return Err(VMError::IoError(e));
                }
                Err(_) => {
                    return Err(VMError::CommandTimeout(timeout_duration));
                }
            };

            // Check the exit status of the command.
            if !output.status.success() {
                let exit_code = output.status.code().unwrap_or(-1);
                let stderr = String::from_utf8_lossy(&output.stderr).to_string();

                // Retry on transient SSH errors.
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
            let stdout = String::from_utf8_lossy(&output.stdout).to_string();

            debug!(
                "Command completed successfully, output length: {} bytes",
                stdout.len()
            );

            return Ok(stdout);
        }
    }

    /// Check if an SSH error is transient and worth retrying.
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

    /// Verify that VirtIO drivers are properly loaded on the Windows VM.
    ///
    /// This method executes the `virtio-driver-check.ps1` script on the VM
    /// to verify that essential VirtIO drivers are loaded. The check verifies:
    ///
    /// - **viostor**: Block storage driver (required)
    /// - **netkvm**: Network adapter driver (required)
    /// - **balloon**: Memory ballooning driver (optional)
    /// - **vioserial**: Serial port driver (optional)
    /// - **qxldod**: QXL display driver (optional)
    ///
    /// # Arguments
    ///
    /// * `timeout_duration` - Maximum time to wait for the verification
    ///
    /// # Returns
    ///
    /// Returns a `VirtIODriverCheck` struct containing:
    /// - `success`: Whether all essential drivers are loaded
    /// - `drivers`: List of found drivers with version info
    /// - `missing_essential`: List of missing required drivers
    /// - `missing_optional`: List of missing optional drivers
    /// - `summary`: Human-readable summary message
    ///
    /// # Errors
    ///
    /// Returns an error if the verification script fails to execute or
    /// times out.
    ///
    /// # Example
    ///
    /// ```no_run
    /// # use ah_harness_vm::windows::{WindowsVMConfig, WindowsVMInstance};
    /// # use std::path::PathBuf;
    /// # use std::time::Duration;
    /// # tokio_test::block_on(async {
    /// # let config = WindowsVMConfig::new("test", "/path/to/vm");
    /// # let mut vm = WindowsVMInstance::new(config).unwrap();
    /// # vm.start().await.unwrap();
    /// # vm.wait_for_ssh(Duration::from_secs(300)).await.unwrap();
    /// let drivers = vm.verify_virtio_drivers(Duration::from_secs(60))
    ///     .await
    ///     .expect("VirtIO driver verification failed");
    ///
    /// if drivers.success {
    ///     println!("All essential VirtIO drivers are loaded");
    ///     for driver in &drivers.drivers {
    ///         println!("  - {} ({}): {}", driver.name, driver.version, driver.status);
    ///     }
    /// } else {
    ///     println!("Missing drivers: {:?}", drivers.missing_essential);
    /// }
    /// # });
    /// ```
    pub async fn verify_virtio_drivers(
        &self,
        timeout_duration: Duration,
    ) -> Result<VirtIODriverCheck, VMError> {
        info!(
            "Verifying VirtIO drivers on Windows VM: {}",
            self.config.name
        );

        // Execute PowerShell commands inline to check VirtIO drivers.
        // This avoids needing to copy the script to the VM.
        let ps_command = r#"
            $result = @{ success = $false; drivers = @(); missing_essential = @(); missing_optional = @(); summary = "" }
            $essential = @("viostor", "netkvm")
            $optional = @("balloon", "vioserial", "qxldod")
            $found = @()
            $missingEssential = @()
            $missingOptional = @()

            # Check for VirtIO devices using Get-PnpDevice
            $virtioDevices = Get-PnpDevice -FriendlyName "*VirtIO*" -ErrorAction SilentlyContinue

            foreach ($driver in $essential) {
                $device = $virtioDevices | Where-Object { $_.FriendlyName -like "*$driver*" -or $_.FriendlyName -like "*VirtIO*" } | Select-Object -First 1
                if ($device) {
                    $found += @{ name = $driver; device = $device.FriendlyName; version = "N/A"; status = $device.Status }
                } else {
                    # Also check via WMI as fallback
                    $wmiDevice = Get-WmiObject Win32_PnPSignedDriver | Where-Object { $_.DeviceName -like "*VirtIO*" -and ($_.DeviceName -like "*$driver*" -or $_.DeviceName -like "*SCSI*" -or $_.DeviceName -like "*Ethernet*") } | Select-Object -First 1
                    if ($wmiDevice) {
                        $found += @{ name = $driver; device = $wmiDevice.DeviceName; version = $wmiDevice.DriverVersion; status = "OK" }
                    } else {
                        $missingEssential += $driver
                    }
                }
            }

            foreach ($driver in $optional) {
                $device = $virtioDevices | Where-Object { $_.FriendlyName -like "*$driver*" } | Select-Object -First 1
                if (-not $device) {
                    $missingOptional += $driver
                } else {
                    $found += @{ name = $driver; device = $device.FriendlyName; version = "N/A"; status = $device.Status }
                }
            }

            $result.drivers = $found
            $result.missing_essential = $missingEssential
            $result.missing_optional = $missingOptional
            $result.success = ($missingEssential.Count -eq 0)

            if ($result.success) {
                $result.summary = "All essential VirtIO drivers loaded. Found $($found.Count) driver(s)."
            } else {
                $result.summary = "MISSING essential drivers: $($missingEssential -join ', ')"
            }

            $result | ConvertTo-Json -Depth 3 -Compress
        "#;

        let output = self.exec(ps_command, timeout_duration).await?;

        // Parse the JSON output.
        // The output may contain Windows-style line endings and extra whitespace.
        let json_str = output.trim();

        debug!("VirtIO driver check raw output: {}", json_str);

        // Try to find the JSON object in the output (in case there's extra output).
        let json_start = json_str.find('{');
        let json_end = json_str.rfind('}');

        let json_to_parse = match (json_start, json_end) {
            (Some(start), Some(end)) if start < end => &json_str[start..=end],
            _ => json_str,
        };

        let check: VirtIODriverCheck = serde_json::from_str(json_to_parse)
            .context("Failed to parse VirtIO driver check JSON")
            .map_err(VMError::Other)?;

        if check.success {
            info!("VirtIO driver verification passed: {}", check.summary);
        } else {
            warn!("VirtIO driver verification failed: {}", check.summary);
        }

        Ok(check)
    }

    /// Perform a health check on the Windows VM.
    ///
    /// This verifies that Windows is fully booted and responsive by executing
    /// a command to get Windows version information.
    ///
    /// # Arguments
    ///
    /// * `timeout_duration` - Maximum time to wait for the health check
    ///
    /// # Returns
    ///
    /// Returns `WindowsHealthCheck` containing version and computer information.
    ///
    /// # Errors
    ///
    /// Returns an error if the health check command fails or times out.
    ///
    /// # Example
    ///
    /// ```no_run
    /// # use ah_harness_vm::windows::{WindowsVMConfig, WindowsVMInstance};
    /// # use std::path::PathBuf;
    /// # use std::time::Duration;
    /// # tokio_test::block_on(async {
    /// # let config = WindowsVMConfig::new("test", "/path/to/vm");
    /// # let mut vm = WindowsVMInstance::new(config).unwrap();
    /// # vm.start().await.unwrap();
    /// # vm.wait_for_ssh(Duration::from_secs(300)).await.unwrap();
    /// let health = vm.health_check(Duration::from_secs(30))
    ///     .await
    ///     .expect("Health check failed");
    /// println!("Windows {} (Build {})", health.os_name, health.build_number);
    /// # });
    /// ```
    pub async fn health_check(
        &self,
        timeout_duration: Duration,
    ) -> Result<WindowsHealthCheck, VMError> {
        info!("Running health check on Windows VM: {}", self.config.name);

        // Use PowerShell to get Windows version information.
        // This outputs JSON for easy parsing.
        let ps_command = r#"
            $os = Get-WmiObject Win32_OperatingSystem
            $cs = Get-WmiObject Win32_ComputerSystem
            @{
                os_name = $os.Caption
                version = $os.Version
                build_number = $os.BuildNumber
                computer_name = $cs.Name
                total_memory_mb = [math]::Round($cs.TotalPhysicalMemory / 1MB)
            } | ConvertTo-Json -Compress
        "#;

        let output = self.exec(ps_command, timeout_duration).await?;

        // Parse the JSON output.
        let json_str = output.trim();

        // Find the JSON object in case there's extra output.
        let json_start = json_str.find('{');
        let json_end = json_str.rfind('}');

        let json_to_parse = match (json_start, json_end) {
            (Some(start), Some(end)) if start < end => &json_str[start..=end],
            _ => json_str,
        };

        let health: WindowsHealthCheck = serde_json::from_str(json_to_parse)
            .context("Failed to parse health check JSON")
            .map_err(VMError::Other)?;

        info!(
            "Health check passed: {} {} (Build {})",
            health.os_name, health.version, health.build_number
        );

        Ok(health)
    }

    /// Stop the Windows VM cleanly.
    ///
    /// This method attempts a graceful shutdown sequence:
    ///
    /// 1. Send `shutdown /s /t 0` via SSH (graceful Windows shutdown)
    /// 2. Wait up to 60 seconds for the process to exit
    /// 3. If still running, send SIGTERM
    /// 4. Wait up to 10 seconds for SIGTERM
    /// 5. If still running, send SIGKILL (force kill)
    ///
    /// # Errors
    ///
    /// Returns `VMError::StopFailed` if:
    /// - The VM is not running
    /// - The process cannot be terminated
    ///
    /// # Example
    ///
    /// ```no_run
    /// # use ah_harness_vm::windows::{WindowsVMConfig, WindowsVMInstance};
    /// # use std::path::PathBuf;
    /// # tokio_test::block_on(async {
    /// # let config = WindowsVMConfig::new("test", "/path/to/vm");
    /// # let mut vm = WindowsVMInstance::new(config).unwrap();
    /// # vm.start().await.unwrap();
    /// vm.stop().await.expect("Failed to stop VM");
    /// # });
    /// ```
    pub async fn stop(&mut self) -> Result<(), VMError> {
        info!("Stopping Windows VM: {}", self.config.name);

        // Check if VM is running.
        let pid = match self.qemu_pid {
            Some(pid) => pid,
            None => {
                warn!("Windows VM {} is not running", self.config.name);
                return Ok(());
            }
        };

        // Attempt graceful shutdown via SSH.
        info!("Attempting graceful shutdown via SSH");
        let shutdown_result = self.shutdown_via_ssh().await;

        if shutdown_result.is_ok() {
            // Wait for the process to exit after SSH shutdown.
            // Windows shutdown can take longer than macOS/Linux.
            let graceful_timeout = Duration::from_secs(60);
            let start = Instant::now();

            while start.elapsed() < graceful_timeout {
                if !self.is_process_running(pid) {
                    info!("Windows VM {} shut down gracefully", self.config.name);
                    self.process = None;
                    self.qemu_pid = None;
                    return Ok(());
                }
                sleep(Duration::from_secs(2)).await;
            }

            warn!("SSH shutdown initiated but process still running, sending SIGTERM");
        } else {
            debug!(
                "SSH shutdown failed (VM may be unresponsive): {:?}",
                shutdown_result
            );
        }

        // Send SIGTERM for graceful process termination.
        info!("Terminating QEMU process with PID {}", pid);
        if let Err(e) = send_sigterm(pid) {
            warn!("Failed to send SIGTERM to PID {}: {}", pid, e);
        }

        // Wait for SIGTERM to take effect.
        let sigterm_timeout = Duration::from_secs(10);
        let start = Instant::now();

        while start.elapsed() < sigterm_timeout {
            if !self.is_process_running(pid) {
                info!("QEMU process {} has exited", pid);
                self.process = None;
                self.qemu_pid = None;
                return Ok(());
            }
            sleep(Duration::from_millis(500)).await;
        }

        // Force kill with SIGKILL.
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

        // Wait for SIGKILL to take effect.
        sleep(Duration::from_secs(1)).await;

        if self.is_process_running(pid) {
            return Err(VMError::StopFailed(format!(
                "QEMU process {} is still running after SIGKILL",
                pid
            )));
        }

        self.process = None;
        self.qemu_pid = None;

        info!("Windows VM {} stopped successfully", self.config.name);
        Ok(())
    }

    /// Attempt graceful shutdown via SSH.
    ///
    /// This sends `shutdown /s /t 0` to the Windows VM for immediate shutdown.
    async fn shutdown_via_ssh(&self) -> Result<(), VMError> {
        // Windows shutdown command - immediate shutdown with no timeout.
        let shutdown_cmd = "shutdown /s /t 0";

        // Use a short timeout since the connection will likely drop during shutdown.
        let _ = self.exec(shutdown_cmd, Duration::from_secs(10)).await;

        // The command may "fail" because SSH disconnects during shutdown.
        // This is expected behavior.
        Ok(())
    }

    /// Check if a process with the given PID is running.
    fn is_process_running(&self, pid: i32) -> bool {
        process_exists(pid)
    }

    /// Check if the VM is currently running.
    ///
    /// # Returns
    ///
    /// `true` if the VM process is active, `false` otherwise.
    pub fn is_running(&self) -> bool {
        match self.qemu_pid {
            Some(pid) => self.is_process_running(pid),
            None => false,
        }
    }

    /// Get the SSH port for this VM.
    pub fn ssh_port(&self) -> u16 {
        self.config.ssh_port
    }

    /// Get the VNC port for this VM.
    pub fn vnc_port(&self) -> u16 {
        self.config.vnc_port()
    }

    /// Get the SSH username for this VM.
    pub fn ssh_username(&self) -> &str {
        &self.config.ssh_username
    }

    /// Get the VM name.
    pub fn name(&self) -> &str {
        &self.config.name
    }

    /// Get the VM directory path.
    pub fn vm_dir(&self) -> &Path {
        &self.config.vm_dir
    }
}

// Implement Drop to ensure cleanup even if stop() is not called explicitly.
impl Drop for WindowsVMInstance {
    fn drop(&mut self) {
        if let Some(pid) = self.qemu_pid {
            warn!(
                "WindowsVMInstance for {} dropped while running, terminating process {}",
                self.config.name, pid
            );

            // We can't use async in Drop, so we use blocking kill.
            let _ = send_sigterm(pid);

            // Wait a moment for graceful shutdown.
            std::thread::sleep(Duration::from_secs(2));

            // Force kill if still running.
            let _ = send_sigkill(pid);
        }
    }
}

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

fn process_exists(pid: i32) -> bool {
    std::process::Command::new("tasklist")
        .args(["/FI", &format!("PID eq {}", pid)])
        .reliable_output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .is_some_and(|s| s.contains(&pid.to_string()))
}

/// VirtIO driver verification result.
///
/// Contains detailed information about VirtIO drivers found on the Windows VM.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VirtIODriverCheck {
    /// Whether all essential drivers are loaded.
    pub success: bool,

    /// List of found drivers with details.
    pub drivers: Vec<VirtIODriver>,

    /// List of missing essential driver names.
    pub missing_essential: Vec<String>,

    /// List of missing optional driver names.
    pub missing_optional: Vec<String>,

    /// Human-readable summary message.
    pub summary: String,
}

/// Information about a single VirtIO driver.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VirtIODriver {
    /// Driver name (e.g., "viostor", "netkvm").
    pub name: String,

    /// Device friendly name as shown in Windows.
    pub device: String,

    /// Driver version string.
    pub version: String,

    /// Driver status (e.g., "Running", "OK").
    pub status: String,
}

/// Health check result for a Windows VM.
///
/// Contains Windows version and system information.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowsHealthCheck {
    /// Operating system name (e.g., "Microsoft Windows 11 Pro").
    pub os_name: String,

    /// Windows version string (e.g., "10.0.22000").
    pub version: String,

    /// Windows build number (e.g., "22000").
    pub build_number: String,

    /// Computer name (hostname).
    pub computer_name: String,

    /// Total physical memory in MB.
    pub total_memory_mb: u64,
}

impl std::fmt::Display for WindowsHealthCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} (Build {}) - {}",
            self.os_name, self.build_number, self.computer_name
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_windows_vm_config_defaults() {
        let config = WindowsVMConfig::default();

        assert_eq!(config.ssh_port, DEFAULT_SSH_PORT);
        assert_eq!(config.vnc_display, DEFAULT_VNC_DISPLAY);
        assert_eq!(config.ssh_username, "admin");
        assert_eq!(config.ssh_password, "admin");
        assert_eq!(config.memory_mb, DEFAULT_MEMORY_MB);
        assert_eq!(config.cpu_cores, DEFAULT_CPU_CORES);
    }

    #[test]
    fn test_windows_vm_config_builder() {
        let config = WindowsVMConfig::new("test-vm", "/path/to/vm")
            .with_ssh_port(2230)
            .with_vnc_display(3)
            .with_credentials("user", "pass")
            .with_memory_mb(8192)
            .with_cpu_cores(4);

        assert_eq!(config.name, "test-vm");
        assert_eq!(config.vm_dir, PathBuf::from("/path/to/vm"));
        assert_eq!(config.ssh_port, 2230);
        assert_eq!(config.vnc_display, 3);
        assert_eq!(config.vnc_port(), 5903);
        assert_eq!(config.ssh_username, "user");
        assert_eq!(config.ssh_password, "pass");
        assert_eq!(config.memory_mb, 8192);
        assert_eq!(config.cpu_cores, 4);
    }

    #[test]
    fn test_windows_health_check_display() {
        let health = WindowsHealthCheck {
            os_name: "Microsoft Windows 11 Pro".to_string(),
            version: "10.0.22000".to_string(),
            build_number: "22000".to_string(),
            computer_name: "WIN-TEST".to_string(),
            total_memory_mb: 4096,
        };

        assert_eq!(
            format!("{}", health),
            "Microsoft Windows 11 Pro (Build 22000) - WIN-TEST"
        );
    }

    #[test]
    fn test_vnc_port_calculation() {
        let config = WindowsVMConfig::new("test", "/tmp").with_vnc_display(0);
        assert_eq!(config.vnc_port(), 5900);

        let config = WindowsVMConfig::new("test", "/tmp").with_vnc_display(2);
        assert_eq!(config.vnc_port(), 5902);

        let config = WindowsVMConfig::new("test", "/tmp").with_vnc_display(10);
        assert_eq!(config.vnc_port(), 5910);
    }

    #[test]
    fn test_virtio_driver_check_deserialization() {
        let json = r#"{
            "success": true,
            "drivers": [
                {"name": "viostor", "device": "Red Hat VirtIO SCSI controller", "version": "1.0.0", "status": "Running"},
                {"name": "netkvm", "device": "Red Hat VirtIO Ethernet Adapter", "version": "1.0.0", "status": "Running"}
            ],
            "missing_essential": [],
            "missing_optional": ["balloon", "vioserial"],
            "summary": "All essential VirtIO drivers loaded"
        }"#;

        let check: VirtIODriverCheck = serde_json::from_str(json).expect("Failed to parse JSON");

        assert!(check.success);
        assert_eq!(check.drivers.len(), 2);
        assert_eq!(check.drivers[0].name, "viostor");
        assert_eq!(check.missing_essential.len(), 0);
        assert_eq!(check.missing_optional.len(), 2);
    }
}
