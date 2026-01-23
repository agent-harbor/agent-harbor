// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! macOS (Darwin) VM lifecycle management for multi-OS testing.
//!
//! This module provides programmatic control over macOS virtual machines running
//! in QEMU with OpenCore bootloader. It handles the unique requirements of macOS
//! virtualization including:
//!
//! - Apple SMC emulation for macOS boot compatibility
//! - OpenCore bootloader configuration
//! - OVMF UEFI firmware
//! - Password-based SSH authentication (sshpass)
//! - Longer boot timeouts (macOS boots slower than Linux)
//!
//! # Architecture
//!
//! The Darwin VM lifecycle is managed through `DarwinVMInstance` which encapsulates:
//! - Configuration (`DarwinVMConfig`)
//! - QEMU process management with macOS-specific arguments
//! - SSH connectivity with password authentication
//! - Graceful shutdown via SSH
//!
//! # Example
//!
//! ```no_run
//! use ah_harness_vm::darwin::{DarwinVMConfig, DarwinVMInstance};
//! use std::path::PathBuf;
//! use std::time::Duration;
//!
//! # tokio_test::block_on(async {
//! let config = DarwinVMConfig {
//!     name: "test-macos-vm".to_string(),
//!     vm_dir: PathBuf::from("/path/to/macos-vm"),
//!     ssh_port: 2225,
//!     vnc_display: 1,
//!     ssh_username: "admin".to_string(),
//!     ssh_password: "admin".to_string(),
//!     memory_mb: 6144,
//!     cpu_cores: 2,
//! };
//!
//! let mut vm = DarwinVMInstance::new(config).expect("Failed to create VM");
//! vm.start().await.expect("Failed to start VM");
//! vm.wait_for_ssh(Duration::from_secs(180)).await.expect("Failed to connect via SSH");
//! vm.stop().await.expect("Failed to stop VM");
//! # });
//! ```
//!
//! # Technical Requirements
//!
//! macOS VMs require:
//! - KVM support (virtualization extensions enabled)
//! - Pre-built macOS VM image from `makeDarwinVM` Nix function
//! - OpenCore bootloader files
//! - OVMF UEFI firmware
//! - `sshpass` for password-based SSH authentication
//!
//! # References
//!
//! - NixThePlanet: <https://github.com/MatthewCroughan/NixThePlanet>
//! - OSX-KVM: <https://github.com/kholia/OSX-KVM>
//! - OpenCore: <https://github.com/acidanthera/OpenCorePkg>
//! - QEMU documentation: <https://www.qemu.org/docs/master/>

use crate::VMError;
use anyhow::{Context, Result};
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio::process::{Child, Command};
use tokio::time::{sleep, timeout};
use tracing::{debug, info, warn};

/// Apple SMC key - required for macOS to boot in QEMU.
///
/// This is a well-known string used by all macOS virtualization projects including
/// OSX-KVM, NixThePlanet, and various Docker macOS solutions. Without this key,
/// macOS will refuse to boot in a virtual environment.
///
/// Reference: <https://github.com/kholia/OSX-KVM>
const APPLE_SMC_KEY: &str = "ourhardworkbythesewordsguardedpleasedontsteal(c)AppleComputerInc";

/// CPU options for macOS compatibility.
///
/// Penryn is a safe baseline CPU type that works across macOS versions.
/// The additional flags enable required instruction sets for modern macOS.
///
/// Reference: <https://github.com/kholia/OSX-KVM/blob/master/OpenCore-Boot.sh>
const CPU_OPTIONS: &str = "+ssse3,+sse4.2,+popcnt,+avx,+aes,+xsave,+xsaveopt,check";

/// Default SSH port for macOS VMs.
///
/// We use 2225 to avoid conflict with Ubuntu VMs which use 2224.
pub const DEFAULT_SSH_PORT: u16 = 2225;

/// Default VNC display number for macOS VMs.
///
/// Display 1 means VNC port 5901 (5900 + display number).
pub const DEFAULT_VNC_DISPLAY: u8 = 1;

/// Default boot timeout in seconds for macOS VMs.
///
/// macOS boots significantly slower than Linux, especially on first boot
/// after installation. 180 seconds should be sufficient for most cases.
pub const DEFAULT_BOOT_TIMEOUT_SECS: u64 = 180;

/// Default memory allocation in MB for macOS VMs.
///
/// macOS requires more memory than typical Linux VMs. 6GB is a reasonable
/// minimum for Ventura and later versions.
pub const DEFAULT_MEMORY_MB: u32 = 6144;

/// Default CPU cores for macOS VMs.
pub const DEFAULT_CPU_CORES: u8 = 2;

/// Configuration for a Darwin (macOS) VM instance.
///
/// This struct contains all the parameters needed to create and manage a macOS VM.
/// Unlike Ubuntu VMs which use SSH key authentication, macOS VMs use password
/// authentication via `sshpass`.
#[derive(Debug, Clone)]
pub struct DarwinVMConfig {
    /// Unique name for this VM instance (used for logging and identification).
    pub name: String,

    /// Path to the VM directory containing:
    /// - `mac_hdd_ng.qcow2`: The macOS disk image
    /// - `OpenCore/`: OpenCore bootloader files
    /// - `OVMF_CODE.fd`: UEFI firmware
    /// - `OVMF_VARS-1920x1080.fd`: UEFI variables
    pub vm_dir: PathBuf,

    /// SSH port on the host that forwards to port 22 in the guest.
    /// Default: 2225
    pub ssh_port: u16,

    /// VNC display number (0-based). The actual port is 5900 + display.
    /// Default: 1 (port 5901)
    pub vnc_display: u8,

    /// Username for SSH connections.
    /// Default: "admin" (created during VM setup)
    pub ssh_username: String,

    /// Password for SSH authentication.
    /// Default: "admin" (set during VM setup)
    ///
    /// Note: This is stored in plain text for test environments only.
    /// Production deployments should use SSH key authentication.
    pub ssh_password: String,

    /// RAM allocation in megabytes.
    /// Default: 6144 (6 GB)
    pub memory_mb: u32,

    /// Number of CPU cores to allocate.
    /// Default: 2
    pub cpu_cores: u8,
}

impl Default for DarwinVMConfig {
    fn default() -> Self {
        Self {
            name: "darwin-vm".to_string(),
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

impl DarwinVMConfig {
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
        let disk_image = self.vm_dir.join("mac_hdd_ng.qcow2");
        let opencore_dir = self.vm_dir.join("OpenCore");
        let ovmf_code = self.vm_dir.join("OVMF_CODE.fd");
        let ovmf_vars = self.vm_dir.join("OVMF_VARS-1920x1080.fd");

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

        if !opencore_dir.exists() {
            return Err(VMError::StartFailed(format!(
                "OpenCore directory not found: {}",
                opencore_dir.display()
            )));
        }

        if !ovmf_code.exists() {
            return Err(VMError::StartFailed(format!(
                "OVMF_CODE.fd not found: {}",
                ovmf_code.display()
            )));
        }

        if !ovmf_vars.exists() {
            return Err(VMError::StartFailed(format!(
                "OVMF_VARS-1920x1080.fd not found: {}",
                ovmf_vars.display()
            )));
        }

        Ok(())
    }
}

/// A managed Darwin (macOS) VM instance.
///
/// This struct represents a running (or startable) macOS VM and provides methods
/// for lifecycle management. The VM is automatically stopped when this instance
/// is dropped, ensuring no orphan QEMU processes remain.
///
/// # Differences from Ubuntu VMs
///
/// - Uses password authentication (sshpass) instead of SSH keys
/// - Requires macOS-specific QEMU arguments (Apple SMC, OpenCore, etc.)
/// - Longer boot times (180s default timeout vs 120s for Ubuntu)
/// - Graceful shutdown via SSH `sudo shutdown -h now`
///
/// # Process Management
///
/// The implementation tracks the QEMU process and ensures proper cleanup:
/// - Process is started directly (not daemonized) for better control
/// - PID is tracked for graceful shutdown
/// - Graceful shutdown attempted via SSH before SIGTERM
/// - SIGKILL used as last resort
pub struct DarwinVMInstance {
    /// Configuration for this VM instance.
    config: DarwinVMConfig,

    /// The QEMU process handle, if the VM is running.
    process: Option<Child>,

    /// PID of the QEMU process.
    qemu_pid: Option<i32>,
}

impl DarwinVMInstance {
    /// Create a new Darwin VM instance with the given configuration.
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
    /// use ah_harness_vm::darwin::{DarwinVMConfig, DarwinVMInstance};
    /// use std::path::PathBuf;
    ///
    /// let config = DarwinVMConfig::new("test-macos", "/path/to/macos-vm");
    /// let vm = DarwinVMInstance::new(config).expect("Failed to create VM");
    /// ```
    pub fn new(config: DarwinVMConfig) -> Result<Self, VMError> {
        info!("Creating Darwin VM instance: {}", config.name);

        // Validate configuration and check required files.
        config.validate()?;

        info!(
            "Darwin VM instance created: {} (VM dir: {})",
            config.name,
            config.vm_dir.display()
        );

        Ok(Self {
            config,
            process: None,
            qemu_pid: None,
        })
    }

    /// Build QEMU arguments for macOS VM.
    ///
    /// This constructs the complex set of arguments required for macOS
    /// virtualization with OpenCore bootloader.
    fn build_qemu_args(&self) -> Vec<String> {
        let vm_dir = &self.config.vm_dir;
        let smp_threads = u32::from(self.config.cpu_cores) * 2;

        vec![
            // KVM acceleration
            "-enable-kvm".to_string(),
            // Memory allocation
            "-m".to_string(),
            self.config.memory_mb.to_string(),
            // CPU configuration for macOS compatibility
            "-cpu".to_string(),
            format!(
                "Penryn,kvm=on,vendor=GenuineIntel,+invtsc,vmware-cpuid-freq=on,{}",
                CPU_OPTIONS
            ),
            // Machine type (Q35 chipset)
            "-machine".to_string(),
            "q35".to_string(),
            // SMP configuration (threads = cores * 2 for hyper-threading simulation)
            "-smp".to_string(),
            format!("{},cores={},sockets=1", smp_threads, self.config.cpu_cores),
            // USB devices for input
            "-usb".to_string(),
            "-device".to_string(),
            "usb-kbd".to_string(),
            "-device".to_string(),
            "usb-tablet".to_string(),
            "-device".to_string(),
            "usb-ehci,id=ehci".to_string(),
            "-device".to_string(),
            "nec-usb-xhci,id=xhci".to_string(),
            "-global".to_string(),
            "nec-usb-xhci.msi=off".to_string(),
            // Apple SMC - required for macOS to boot
            "-device".to_string(),
            format!("isa-applesmc,osk={}", APPLE_SMC_KEY),
            // UEFI firmware
            "-drive".to_string(),
            format!(
                "if=pflash,format=raw,readonly=on,file={}",
                vm_dir.join("OVMF_CODE.fd").display()
            ),
            "-drive".to_string(),
            format!(
                "if=pflash,format=raw,readonly=on,file={}",
                vm_dir.join("OVMF_VARS-1920x1080.fd").display()
            ),
            // SMBIOS type 2 (baseboard information)
            "-smbios".to_string(),
            "type=2".to_string(),
            // Audio device
            "-device".to_string(),
            "ich9-intel-hda".to_string(),
            "-device".to_string(),
            "hda-duplex".to_string(),
            // OpenCore boot drive (snapshot mode for safety)
            "-drive".to_string(),
            format!(
                "id=OpenCoreBoot,if=virtio,snapshot=on,format=qcow2,file={}",
                vm_dir.join("OpenCore/OpenCore.qcow2").display()
            ),
            // macOS disk drive
            "-drive".to_string(),
            format!(
                "id=MacHDD,if=virtio,file={},format=qcow2",
                vm_dir.join("mac_hdd_ng.qcow2").display()
            ),
            // Network with SSH port forwarding
            "-netdev".to_string(),
            format!(
                "user,id=net0,hostfwd=tcp:127.0.0.1:{}-:22",
                self.config.ssh_port
            ),
            "-device".to_string(),
            "virtio-net-pci,netdev=net0,id=net0,mac=52:54:00:c9:18:27".to_string(),
            // VGA output
            "-device".to_string(),
            "virtio-vga".to_string(),
            // QEMU monitor for scripted control
            "-monitor".to_string(),
            "unix:qemu-monitor-socket,server,nowait".to_string(),
            // VNC for remote display
            "-vnc".to_string(),
            format!("0.0.0.0:{}", self.config.vnc_display),
            // No graphical output (headless mode for testing)
            "-nographic".to_string(),
            "-serial".to_string(),
            "none".to_string(),
        ]
    }

    /// Start the macOS VM.
    ///
    /// This method launches the QEMU process with macOS-specific arguments
    /// including OpenCore bootloader and Apple SMC emulation.
    ///
    /// Unlike Ubuntu VMs, the process is not daemonized to allow for
    /// better process control and cleanup.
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
    /// # use ah_harness_vm::darwin::{DarwinVMConfig, DarwinVMInstance};
    /// # use std::path::PathBuf;
    /// # tokio_test::block_on(async {
    /// # let config = DarwinVMConfig::new("test", "/path/to/vm");
    /// # let mut vm = DarwinVMInstance::new(config).unwrap();
    /// vm.start().await.expect("Failed to start VM");
    /// # });
    /// ```
    pub async fn start(&mut self) -> Result<(), VMError> {
        info!("Starting Darwin VM: {}", self.config.name);

        // Check if VM is already running.
        if self.process.is_some() {
            warn!("Darwin VM {} is already running", self.config.name);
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
            "Darwin VM {} started with PID {} (SSH: {}, VNC: {})",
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

    /// Wait for SSH to become available on the macOS VM.
    ///
    /// This method polls the SSH port until a connection can be established.
    /// macOS VMs typically take longer to boot than Linux VMs, so the default
    /// timeout is 180 seconds.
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
    /// # use ah_harness_vm::darwin::{DarwinVMConfig, DarwinVMInstance};
    /// # use std::path::PathBuf;
    /// # use std::time::Duration;
    /// # tokio_test::block_on(async {
    /// # let config = DarwinVMConfig::new("test", "/path/to/vm");
    /// # let mut vm = DarwinVMInstance::new(config).unwrap();
    /// # vm.start().await.unwrap();
    /// // macOS needs more time to boot
    /// vm.wait_for_ssh(Duration::from_secs(180))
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
        // We use a longer interval than Ubuntu since macOS boots slower.
        let poll_interval = Duration::from_secs(6);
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
    /// required for macOS VMs that don't have SSH keys pre-configured.
    ///
    /// # Returns
    ///
    /// `true` if the SSH command succeeds, `false` otherwise.
    async fn test_ssh_connection(&self) -> bool {
        // Use sshpass for password authentication.
        // This is less secure than key-based auth but necessary for macOS VMs
        // where we haven't pre-configured SSH keys.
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

    /// Execute a command on the macOS VM via SSH.
    ///
    /// This method runs an arbitrary command on the VM and returns its output.
    /// The command is executed via SSH with password authentication.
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
    /// # Example
    ///
    /// ```no_run
    /// # use ah_harness_vm::darwin::{DarwinVMConfig, DarwinVMInstance};
    /// # use std::path::PathBuf;
    /// # use std::time::Duration;
    /// # tokio_test::block_on(async {
    /// # let config = DarwinVMConfig::new("test", "/path/to/vm");
    /// # let mut vm = DarwinVMInstance::new(config).unwrap();
    /// # vm.start().await.unwrap();
    /// # vm.wait_for_ssh(Duration::from_secs(180)).await.unwrap();
    /// let output = vm.exec("sw_vers", Duration::from_secs(30))
    ///     .await
    ///     .expect("Failed to execute command");
    /// println!("macOS version: {}", output);
    /// # });
    /// ```
    pub async fn exec(&self, command: &str, timeout_duration: Duration) -> Result<String, VMError> {
        info!(
            "Executing command on Darwin VM {}: {}",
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

    /// Perform a health check on the macOS VM using `sw_vers`.
    ///
    /// This verifies that macOS is fully booted and responsive by executing
    /// the `sw_vers` command which returns macOS version information.
    ///
    /// # Arguments
    ///
    /// * `timeout_duration` - Maximum time to wait for the health check
    ///
    /// # Returns
    ///
    /// Returns `DarwinHealthCheck` containing version information on success.
    ///
    /// # Errors
    ///
    /// Returns an error if the health check command fails or times out.
    ///
    /// # Example
    ///
    /// ```no_run
    /// # use ah_harness_vm::darwin::{DarwinVMConfig, DarwinVMInstance};
    /// # use std::path::PathBuf;
    /// # use std::time::Duration;
    /// # tokio_test::block_on(async {
    /// # let config = DarwinVMConfig::new("test", "/path/to/vm");
    /// # let mut vm = DarwinVMInstance::new(config).unwrap();
    /// # vm.start().await.unwrap();
    /// # vm.wait_for_ssh(Duration::from_secs(180)).await.unwrap();
    /// let health = vm.health_check(Duration::from_secs(30))
    ///     .await
    ///     .expect("Health check failed");
    /// println!("macOS {}", health.product_version);
    /// # });
    /// ```
    pub async fn health_check(
        &self,
        timeout_duration: Duration,
    ) -> Result<DarwinHealthCheck, VMError> {
        info!("Running health check on Darwin VM: {}", self.config.name);

        let output = self.exec("sw_vers", timeout_duration).await?;

        // Parse sw_vers output.
        // Example output:
        // ProductName:		macOS
        // ProductVersion:		13.0
        // BuildVersion:		22A380
        let mut product_name = String::new();
        let mut product_version = String::new();
        let mut build_version = String::new();

        for line in output.lines() {
            if let Some((key, value)) = line.split_once(':') {
                let key = key.trim();
                let value = value.trim();
                match key {
                    "ProductName" => product_name = value.to_string(),
                    "ProductVersion" => product_version = value.to_string(),
                    "BuildVersion" => build_version = value.to_string(),
                    _ => {}
                }
            }
        }

        if product_name.is_empty() || product_version.is_empty() {
            return Err(VMError::Other(anyhow::anyhow!(
                "Health check failed: unexpected sw_vers output: {}",
                output
            )));
        }

        info!(
            "Health check passed: {} {} ({})",
            product_name, product_version, build_version
        );

        Ok(DarwinHealthCheck {
            product_name,
            product_version,
            build_version,
        })
    }

    /// Stop the macOS VM cleanly.
    ///
    /// This method attempts a graceful shutdown sequence:
    ///
    /// 1. Send `sudo shutdown -h now` via SSH (graceful macOS shutdown)
    /// 2. Wait up to 30 seconds for the process to exit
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
    /// # use ah_harness_vm::darwin::{DarwinVMConfig, DarwinVMInstance};
    /// # use std::path::PathBuf;
    /// # tokio_test::block_on(async {
    /// # let config = DarwinVMConfig::new("test", "/path/to/vm");
    /// # let mut vm = DarwinVMInstance::new(config).unwrap();
    /// # vm.start().await.unwrap();
    /// vm.stop().await.expect("Failed to stop VM");
    /// # });
    /// ```
    pub async fn stop(&mut self) -> Result<(), VMError> {
        info!("Stopping Darwin VM: {}", self.config.name);

        // Check if VM is running.
        let pid = match self.qemu_pid {
            Some(pid) => pid,
            None => {
                warn!("Darwin VM {} is not running", self.config.name);
                return Ok(());
            }
        };

        // Attempt graceful shutdown via SSH.
        info!("Attempting graceful shutdown via SSH");
        let shutdown_result = self.shutdown_via_ssh().await;

        if shutdown_result.is_ok() {
            // Wait for the process to exit after SSH shutdown.
            let graceful_timeout = Duration::from_secs(30);
            let start = Instant::now();

            while start.elapsed() < graceful_timeout {
                if !self.is_process_running(pid) {
                    info!("Darwin VM {} shut down gracefully", self.config.name);
                    self.process = None;
                    self.qemu_pid = None;
                    return Ok(());
                }
                sleep(Duration::from_secs(1)).await;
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
        if let Err(e) = kill(Pid::from_raw(pid), Signal::SIGTERM) {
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
        if let Err(e) = kill(Pid::from_raw(pid), Signal::SIGKILL) {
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

        info!("Darwin VM {} stopped successfully", self.config.name);
        Ok(())
    }

    /// Attempt graceful shutdown via SSH.
    ///
    /// This sends `sudo shutdown -h now` to the macOS VM.
    async fn shutdown_via_ssh(&self) -> Result<(), VMError> {
        // macOS requires sudo for shutdown. We pipe the password to sudo -S.
        let shutdown_cmd = format!(
            "echo '{}' | sudo -S shutdown -h now",
            self.config.ssh_password
        );

        // Use a short timeout since the connection will likely drop during shutdown.
        let _ = self.exec(&shutdown_cmd, Duration::from_secs(10)).await;

        // The command may "fail" because SSH disconnects during shutdown.
        // This is expected behavior.
        Ok(())
    }

    /// Check if a process with the given PID is running.
    fn is_process_running(&self, pid: i32) -> bool {
        kill(Pid::from_raw(pid), None).is_ok()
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
impl Drop for DarwinVMInstance {
    fn drop(&mut self) {
        if let Some(pid) = self.qemu_pid {
            warn!(
                "DarwinVMInstance for {} dropped while running, terminating process {}",
                self.config.name, pid
            );

            // We can't use async in Drop, so we use blocking kill.
            let _ = kill(Pid::from_raw(pid), Signal::SIGTERM);

            // Wait a moment for graceful shutdown.
            std::thread::sleep(Duration::from_secs(2));

            // Force kill if still running.
            let _ = kill(Pid::from_raw(pid), Signal::SIGKILL);
        }
    }
}

/// Health check result for a Darwin VM.
///
/// Contains macOS version information retrieved via `sw_vers`.
#[derive(Debug, Clone)]
pub struct DarwinHealthCheck {
    /// Product name (e.g., "macOS").
    pub product_name: String,

    /// Product version (e.g., "13.0").
    pub product_version: String,

    /// Build version (e.g., "22A380").
    pub build_version: String,
}

impl std::fmt::Display for DarwinHealthCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} {} ({})",
            self.product_name, self.product_version, self.build_version
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_darwin_vm_config_defaults() {
        let config = DarwinVMConfig::default();

        assert_eq!(config.ssh_port, DEFAULT_SSH_PORT);
        assert_eq!(config.vnc_display, DEFAULT_VNC_DISPLAY);
        assert_eq!(config.ssh_username, "admin");
        assert_eq!(config.ssh_password, "admin");
        assert_eq!(config.memory_mb, DEFAULT_MEMORY_MB);
        assert_eq!(config.cpu_cores, DEFAULT_CPU_CORES);
    }

    #[test]
    fn test_darwin_vm_config_builder() {
        let config = DarwinVMConfig::new("test-vm", "/path/to/vm")
            .with_ssh_port(2226)
            .with_vnc_display(2)
            .with_credentials("user", "pass")
            .with_memory_mb(8192)
            .with_cpu_cores(4);

        assert_eq!(config.name, "test-vm");
        assert_eq!(config.vm_dir, PathBuf::from("/path/to/vm"));
        assert_eq!(config.ssh_port, 2226);
        assert_eq!(config.vnc_display, 2);
        assert_eq!(config.vnc_port(), 5902);
        assert_eq!(config.ssh_username, "user");
        assert_eq!(config.ssh_password, "pass");
        assert_eq!(config.memory_mb, 8192);
        assert_eq!(config.cpu_cores, 4);
    }

    #[test]
    fn test_darwin_health_check_display() {
        let health = DarwinHealthCheck {
            product_name: "macOS".to_string(),
            product_version: "13.0".to_string(),
            build_version: "22A380".to_string(),
        };

        assert_eq!(format!("{}", health), "macOS 13.0 (22A380)");
    }

    #[test]
    fn test_vnc_port_calculation() {
        let config = DarwinVMConfig::new("test", "/tmp").with_vnc_display(0);
        assert_eq!(config.vnc_port(), 5900);

        let config = DarwinVMConfig::new("test", "/tmp").with_vnc_display(1);
        assert_eq!(config.vnc_port(), 5901);

        let config = DarwinVMConfig::new("test", "/tmp").with_vnc_display(10);
        assert_eq!(config.vnc_port(), 5910);
    }
}
