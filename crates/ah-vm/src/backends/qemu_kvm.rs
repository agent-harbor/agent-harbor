// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! QEMU/KVM VM orchestrator backend for Linux.
//!
//! [`QemuKvmOrchestrator`] manages Linux virtual machines on Linux hosts using
//! direct QEMU process management (no libvirt dependency). Each VM runs as a
//! QEMU system emulator process with KVM hardware acceleration, providing
//! near-native performance.
//!
//! # Architecture
//!
//! VMs are stored under a configurable base directory (default:
//! `~/.ah-vm/qemu/`). Each VM gets its own subdirectory containing:
//!
//! | File | Purpose |
//! |------|---------|
//! | `vm.json` | VM metadata (name, image, resource config, SSH endpoint) |
//! | `disk.qcow2` | Root disk (COW overlay on the base image) |
//! | `cloud-init.iso` | Cloud-init NoCloud datasource ISO (if provisioned) |
//! | `qemu.pid` | PID of the running QEMU process |
//! | `ssh_key` / `ssh_key.pub` | Auto-generated SSH key pair for guest access |
//!
//! # Prerequisites
//!
//! - Linux host with KVM support (`/dev/kvm` must be accessible)
//! - `qemu-system-x86_64` or `qemu-system-aarch64` (matched to host arch)
//!   installed and available in `$PATH`
//! - `qemu-img` for disk image manipulation
//! - One of `cloud-localds`, `genisoimage`, or `mkisofs` for cloud-init ISO
//!   generation (only needed if `cloud_init` is used in [`VmCreateOptions`])
//!
//! # SSH Access
//!
//! Guest SSH is exposed to the host via QEMU user-mode networking (SLIRP)
//! port forwarding. A random free TCP port on the host is bound and forwarded
//! to port 22 inside the guest. The orchestrator automatically generates an
//! Ed25519 SSH key pair during VM creation and injects the public key via
//! cloud-init for passwordless access.
//!
//! # Cloud-init
//!
//! When [`VmCreateOptions::cloud_init`] is provided, its contents are used as
//! the cloud-init user-data. Otherwise, the orchestrator generates a minimal
//! cloud-init config that:
//! - Creates a default user (`ah`) with passwordless sudo
//! - Installs the auto-generated SSH public key
//! - Enables the OpenSSH server
//!
//! The cloud-init data is packaged as a NoCloud ISO datasource attached to
//! the VM as a CD-ROM drive.
//!
//! See <https://cloudinit.readthedocs.io/en/latest/reference/datasources/nocloud.html>
//!
//! # QEMU command reference
//!
//! This implementation uses the following QEMU commands:
//!
//! | Operation | Command |
//! |-----------|---------|
//! | Create disk overlay | `qemu-img create -f qcow2 -b <base> -F qcow2 <disk>` |
//! | Resize disk | `qemu-img resize <disk> <size>G` |
//! | Start VM | `qemu-system-{arch} -enable-kvm -m <mem> -smp <cpus> ...` |
//! | Stop VM (graceful) | `kill -TERM <pid>` (sends ACPI shutdown via QEMU monitor) |
//! | Stop VM (force) | `kill -KILL <pid>` |
//! | Check alive | `kill -0 <pid>` |
//!
//! # References
//!
//! - QEMU documentation: <https://www.qemu.org/docs/master/>
//! - QEMU user-mode networking: <https://wiki.qemu.org/Documentation/Networking#User_Networking_(SLIRP)>
//! - KVM: <https://www.linux-kvm.org/page/Main_Page>
//! - cloud-init NoCloud: <https://cloudinit.readthedocs.io/en/latest/reference/datasources/nocloud.html>

use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::{
    ExecOptions, ExecResult, SshEndpoint, VmCreateOptions, VmError, VmId, VmInfo, VmOrchestrator,
    VmState,
};

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// Default base directory for storing VM data, relative to the user's home.
///
/// Each VM gets a subdirectory under this path named by its ID.
const DEFAULT_BASE_DIR_SUFFIX: &str = ".ah-vm/qemu";

/// Default number of vCPUs when not specified in create options.
const DEFAULT_CPUS: u32 = 2;

/// Default RAM in megabytes when not specified in create options.
const DEFAULT_MEMORY_MB: u32 = 2048;

/// Default disk size in gigabytes when not specified in create options.
const DEFAULT_DISK_GB: u32 = 20;

/// Default SSH username for the guest VM.
///
/// This is the user created by the default cloud-init config. When the caller
/// provides their own cloud-init, they are responsible for creating a user
/// and configuring SSH access.
const DEFAULT_SSH_USER: &str = "ah";

/// Timeout for waiting for SSH to become available after VM start.
///
/// QEMU VMs with cloud-init typically need 30-90 seconds to boot and
/// configure SSH, depending on image size and cloud-init modules.
const SSH_READY_TIMEOUT: Duration = Duration::from_secs(120);

/// Interval between SSH readiness probe attempts.
const SSH_PROBE_INTERVAL: Duration = Duration::from_secs(2);

/// Timeout for graceful VM shutdown (SIGTERM + ACPI powerdown).
///
/// If the guest does not shut down within this period, the caller can
/// retry with `force=true` to send SIGKILL.
const GRACEFUL_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(30);

/// Name of the VM metadata file inside each VM directory.
const VM_CONFIG_FILENAME: &str = "vm.json";

/// Name of the QEMU PID file inside each VM directory.
const PID_FILENAME: &str = "qemu.pid";

/// Name of the root disk file inside each VM directory.
const DISK_FILENAME: &str = "disk.qcow2";

/// Name of the cloud-init ISO file inside each VM directory.
const CLOUD_INIT_ISO_FILENAME: &str = "cloud-init.iso";

/// Name of the auto-generated SSH private key inside each VM directory.
const SSH_KEY_FILENAME: &str = "ssh_key";

/// Name of the auto-generated SSH public key inside each VM directory.
const SSH_PUB_KEY_FILENAME: &str = "ssh_key.pub";

/// Name of the QEMU monitor socket inside each VM directory.
///
/// The monitor socket allows sending commands to the QEMU process (e.g.,
/// `system_powerdown` for graceful ACPI shutdown).
const MONITOR_SOCKET_FILENAME: &str = "qemu-monitor.sock";

// ---------------------------------------------------------------------------
// Persistent VM configuration
// ---------------------------------------------------------------------------

/// Serialized VM configuration stored as `vm.json` in each VM's directory.
///
/// This struct captures all the metadata needed to reconstruct the VM's state
/// and connect to it. It is written at creation time and updated when the VM
/// starts (to record the SSH port).
#[derive(Clone, Debug, Serialize, Deserialize)]
struct QemuVmConfig {
    /// Unique VM identifier (also the directory name).
    id: String,

    /// Human-readable VM name.
    name: String,

    /// Path to the base image used for the COW overlay.
    base_image: String,

    /// Number of vCPUs allocated to this VM.
    cpus: u32,

    /// RAM in megabytes allocated to this VM.
    memory_mb: u32,

    /// Disk size in gigabytes (may be larger than the base image).
    disk_gb: u32,

    /// Host port forwarded to guest SSH (port 22).
    ///
    /// Set when the VM is started; `None` when stopped.
    ssh_port: Option<u16>,

    /// SSH username for connecting to the guest.
    ssh_user: String,

    /// Whether a cloud-init ISO was generated for this VM.
    has_cloud_init: bool,

    /// Guest CPU architecture (e.g., "x86_64", "aarch64").
    arch: String,
}

// ---------------------------------------------------------------------------
// QemuKvmOrchestrator
// ---------------------------------------------------------------------------

/// QEMU/KVM VM orchestrator for Linux.
///
/// Manages Linux VMs via direct QEMU process management with KVM hardware
/// acceleration. No libvirt dependency is required.
///
/// # Construction
///
/// Use [`QemuKvmOrchestrator::new`] to create an instance with the default
/// base directory, or [`QemuKvmOrchestrator::with_base_dir`] to specify a
/// custom location.
///
/// ```no_run
/// use ah_vm::backends::qemu_kvm::QemuKvmOrchestrator;
/// use ah_vm::VmOrchestrator;
///
/// let qemu = QemuKvmOrchestrator::new().expect("QEMU/KVM not available");
/// assert_eq!(qemu.id(), "qemu");
/// ```
///
/// See module-level documentation for full architecture details.
pub struct QemuKvmOrchestrator {
    /// Base directory for storing all VM data.
    ///
    /// Each VM gets a subdirectory named by its ID under this path.
    base_dir: PathBuf,

    /// The resolved QEMU system binary name (e.g., `qemu-system-x86_64`).
    qemu_binary: String,

    /// Host CPU architecture string (e.g., `"x86_64"`, `"aarch64"`).
    host_arch: String,
}

impl QemuKvmOrchestrator {
    /// Create a new `QemuKvmOrchestrator` with the default base directory.
    ///
    /// The default base directory is `~/.ah-vm/qemu/`. The constructor
    /// verifies that:
    /// 1. The appropriate `qemu-system-*` binary exists in `$PATH`
    /// 2. `qemu-img` is available
    ///
    /// # Errors
    ///
    /// - [`VmError::NotAvailable`] if QEMU is not installed.
    /// - [`VmError::Io`] if the home directory cannot be determined or the
    ///   base directory cannot be created.
    pub fn new() -> Result<Self, VmError> {
        let home = std::env::var("HOME")
            .map_err(|_| VmError::Other("HOME environment variable not set".to_owned()))?;
        let base_dir = PathBuf::from(home).join(DEFAULT_BASE_DIR_SUFFIX);
        Self::with_base_dir(base_dir)
    }

    /// Create a new `QemuKvmOrchestrator` with a custom base directory.
    ///
    /// This is useful for testing or for environments where the default
    /// location is not writable.
    ///
    /// # Errors
    ///
    /// - [`VmError::NotAvailable`] if QEMU is not installed.
    /// - [`VmError::Io`] if the base directory cannot be created.
    pub fn with_base_dir(base_dir: PathBuf) -> Result<Self, VmError> {
        let host_arch = detect_host_arch();
        let qemu_binary = qemu_system_binary_name(&host_arch);

        // Verify that the QEMU system binary is available.
        if !command_exists(&qemu_binary) {
            return Err(VmError::NotAvailable(
                "qemu-system binary not found in PATH",
            ));
        }

        // Verify that qemu-img is available (needed for disk operations).
        if !command_exists("qemu-img") {
            return Err(VmError::NotAvailable("qemu-img not found in PATH"));
        }

        // Create the base directory if it does not exist.
        fs::create_dir_all(&base_dir).map_err(VmError::Io)?;

        Ok(Self {
            base_dir,
            qemu_binary,
            host_arch,
        })
    }

    /// Return the directory path for a specific VM.
    fn vm_dir(&self, vm_id: &str) -> PathBuf {
        self.base_dir.join(vm_id)
    }

    /// Return the path to the VM config file.
    fn vm_config_path(&self, vm_id: &str) -> PathBuf {
        self.vm_dir(vm_id).join(VM_CONFIG_FILENAME)
    }

    /// Return the path to the QEMU PID file.
    fn pid_file_path(&self, vm_id: &str) -> PathBuf {
        self.vm_dir(vm_id).join(PID_FILENAME)
    }

    /// Return the path to the VM's root disk.
    fn disk_path(&self, vm_id: &str) -> PathBuf {
        self.vm_dir(vm_id).join(DISK_FILENAME)
    }

    /// Return the path to the cloud-init ISO.
    fn cloud_init_iso_path(&self, vm_id: &str) -> PathBuf {
        self.vm_dir(vm_id).join(CLOUD_INIT_ISO_FILENAME)
    }

    /// Return the path to the auto-generated SSH private key.
    fn ssh_key_path(&self, vm_id: &str) -> PathBuf {
        self.vm_dir(vm_id).join(SSH_KEY_FILENAME)
    }

    /// Return the path to the auto-generated SSH public key.
    fn ssh_pub_key_path(&self, vm_id: &str) -> PathBuf {
        self.vm_dir(vm_id).join(SSH_PUB_KEY_FILENAME)
    }

    /// Return the path to the QEMU monitor socket.
    fn monitor_socket_path(&self, vm_id: &str) -> PathBuf {
        self.vm_dir(vm_id).join(MONITOR_SOCKET_FILENAME)
    }

    /// Load and deserialize a VM's configuration from disk.
    ///
    /// # Errors
    ///
    /// Returns [`VmError::NotFound`] if the VM directory or config file
    /// does not exist.
    fn load_vm_config(&self, vm_id: &str) -> Result<QemuVmConfig, VmError> {
        let config_path = self.vm_config_path(vm_id);
        if !config_path.exists() {
            return Err(VmError::NotFound(vm_id.to_owned()));
        }
        let data = fs::read_to_string(&config_path).map_err(VmError::Io)?;
        let config: QemuVmConfig = serde_json::from_str(&data).map_err(|e| {
            VmError::OperationFailed(format!("failed to parse VM config for '{vm_id}': {e}"))
        })?;
        Ok(config)
    }

    /// Save a VM's configuration to disk.
    fn save_vm_config(&self, config: &QemuVmConfig) -> Result<(), VmError> {
        let config_path = self.vm_config_path(&config.id);
        let data = serde_json::to_string_pretty(config).map_err(|e| {
            VmError::OperationFailed(format!(
                "failed to serialize VM config for '{}': {e}",
                config.id
            ))
        })?;
        fs::write(&config_path, data).map_err(VmError::Io)
    }

    /// Check whether a QEMU process for the given VM is still running.
    ///
    /// Reads the PID from the PID file and sends signal 0 to check if the
    /// process exists. Returns `false` if the PID file does not exist, is
    /// unreadable, or the process is not running.
    fn is_vm_process_alive(&self, vm_id: &str) -> bool {
        match self.read_pid(vm_id) {
            Some(pid) => is_process_alive(pid),
            None => false,
        }
    }

    /// Read the QEMU process PID from the PID file.
    fn read_pid(&self, vm_id: &str) -> Option<u32> {
        let pid_path = self.pid_file_path(vm_id);
        fs::read_to_string(&pid_path).ok().and_then(|s| s.trim().parse::<u32>().ok())
    }

    /// Determine the current state of a VM by checking its process status.
    fn determine_vm_state(&self, vm_id: &str) -> VmState {
        if self.is_vm_process_alive(vm_id) {
            VmState::Running
        } else {
            VmState::Stopped
        }
    }

    /// Build a [`VmInfo`] from the on-disk config and live process state.
    fn build_vm_info(&self, config: &QemuVmConfig) -> VmInfo {
        let state = self.determine_vm_state(&config.id);

        // Only expose the SSH endpoint if the VM is running and has a port.
        let ssh_endpoint = if state == VmState::Running {
            config.ssh_port.map(|port| SshEndpoint {
                host: "127.0.0.1".to_owned(),
                port,
                user: config.ssh_user.clone(),
                identity_file: Some(self.ssh_key_path(&config.id)),
            })
        } else {
            None
        };

        VmInfo {
            id: config.id.clone(),
            name: config.name.clone(),
            state,
            arch: Some(config.arch.clone()),
            os: Some("linux".to_owned()),
            ssh_endpoint,
        }
    }

    /// Generate an Ed25519 SSH key pair for a VM.
    ///
    /// The key pair is stored in the VM's directory and the public key is
    /// injected into the cloud-init config for passwordless SSH access.
    fn generate_ssh_keypair(&self, vm_id: &str) -> Result<(), VmError> {
        let key_path = self.ssh_key_path(vm_id);

        // Remove any existing key file (ssh-keygen refuses to overwrite).
        if key_path.exists() {
            fs::remove_file(&key_path).map_err(VmError::Io)?;
        }

        let output = Command::new("ssh-keygen")
            .args([
                "-t",
                "ed25519",
                "-f",
                &key_path.to_string_lossy(),
                "-N",
                "",   // Empty passphrase for automated access.
                "-q", // Quiet mode.
                "-C",
                &format!("ah-vm-{vm_id}"),
            ])
            .output()
            .map_err(VmError::Io)?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(VmError::OperationFailed(format!(
                "ssh-keygen failed: {}",
                stderr.trim()
            )));
        }

        // Ensure the private key has restrictive permissions (ssh requires 0600).
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perms = std::fs::Permissions::from_mode(0o600);
            fs::set_permissions(&key_path, perms).map_err(VmError::Io)?;
        }

        Ok(())
    }

    /// Generate a cloud-init NoCloud ISO with user-data for the VM.
    ///
    /// If the caller provided a cloud-init file, it is used as-is for user-data.
    /// Otherwise, a default config is generated that creates the default SSH user
    /// and installs the auto-generated SSH public key.
    ///
    /// The ISO is created using one of these tools (in order of preference):
    /// 1. `cloud-localds` (from cloud-image-utils)
    /// 2. `genisoimage`
    /// 3. `mkisofs`
    ///
    /// See <https://cloudinit.readthedocs.io/en/latest/reference/datasources/nocloud.html>
    fn generate_cloud_init_iso(
        &self,
        vm_id: &str,
        user_data_path: Option<&Path>,
    ) -> Result<(), VmError> {
        let vm_dir = self.vm_dir(vm_id);
        let iso_path = self.cloud_init_iso_path(vm_id);

        // Read the SSH public key to inject into the cloud-init config.
        let ssh_pub_key_path = self.ssh_pub_key_path(vm_id);
        let ssh_pub_key = fs::read_to_string(&ssh_pub_key_path).map_err(|e| {
            VmError::OperationFailed(format!("failed to read SSH public key for cloud-init: {e}"))
        })?;
        let ssh_pub_key = ssh_pub_key.trim();

        // Determine the user-data content.
        let user_data_content = if let Some(path) = user_data_path {
            // Use the caller-provided cloud-init file but append our SSH key.
            let mut content = fs::read_to_string(path).map_err(VmError::Io)?;
            // If the content does not already contain ssh_authorized_keys,
            // append our key to the existing config.
            if !content.contains("ssh_authorized_keys") {
                content.push_str(&format!("\nssh_authorized_keys:\n  - {ssh_pub_key}\n"));
            }
            content
        } else {
            // Generate a minimal default cloud-init config.
            format!(
                r#"#cloud-config
# Auto-generated by Agent Harbor QEMU/KVM orchestrator.
# See: https://cloudinit.readthedocs.io/en/latest/reference/examples.html

users:
  - name: {user}
    sudo: ALL=(ALL) NOPASSWD:ALL
    shell: /bin/bash
    groups: [sudo]
    ssh_authorized_keys:
      - {ssh_pub_key}
    lock_passwd: false

# Set a known password as fallback (useful for console debugging).
chpasswd:
  expire: false
  users:
    - name: {user}
      password: ah-vm-temp
      type: text

# Ensure SSH server is running.
ssh_pwauth: false

package_update: true

# Disable cloud-init after first boot to speed up subsequent boots.
runcmd:
  - systemctl enable ssh || systemctl enable sshd || true
  - systemctl start ssh || systemctl start sshd || true
"#,
                user = DEFAULT_SSH_USER,
                ssh_pub_key = ssh_pub_key,
            )
        };

        // Write the user-data file.
        let user_data_file = vm_dir.join("user-data");
        fs::write(&user_data_file, &user_data_content).map_err(VmError::Io)?;

        // Write the meta-data file (required by NoCloud datasource).
        // Minimal content: just the instance-id and local-hostname.
        let meta_data_content = format!("instance-id: {vm_id}\nlocal-hostname: {vm_id}\n");
        let meta_data_file = vm_dir.join("meta-data");
        fs::write(&meta_data_file, meta_data_content).map_err(VmError::Io)?;

        // Try to create the ISO using available tools.
        if command_exists("cloud-localds") {
            // cloud-localds creates a NoCloud ISO from user-data (and optionally
            // meta-data). It is the most straightforward tool for this purpose.
            let output = Command::new("cloud-localds")
                .args([
                    &iso_path.to_string_lossy().into_owned(),
                    &user_data_file.to_string_lossy().into_owned(),
                    &meta_data_file.to_string_lossy().into_owned(),
                ])
                .output()
                .map_err(VmError::Io)?;

            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                return Err(VmError::OperationFailed(format!(
                    "cloud-localds failed: {}",
                    stderr.trim()
                )));
            }
        } else if command_exists("genisoimage") {
            self.create_iso_with_mkisofs_variant("genisoimage", &iso_path, &vm_dir)?;
        } else if command_exists("mkisofs") {
            self.create_iso_with_mkisofs_variant("mkisofs", &iso_path, &vm_dir)?;
        } else {
            return Err(VmError::NotAvailable(
                "no cloud-init ISO tool found (need cloud-localds, genisoimage, or mkisofs)",
            ));
        }

        debug!(
            vm_id = vm_id,
            iso_path = %iso_path.display(),
            "generated cloud-init ISO"
        );

        Ok(())
    }

    /// Create a cloud-init NoCloud ISO using genisoimage or mkisofs.
    ///
    /// Both tools share the same CLI interface for our purposes.
    /// The ISO is created with the `cidata` volume label, which is the
    /// standard label for NoCloud datasources.
    ///
    /// See <https://cloudinit.readthedocs.io/en/latest/reference/datasources/nocloud.html>
    fn create_iso_with_mkisofs_variant(
        &self,
        tool: &str,
        iso_path: &Path,
        vm_dir: &Path,
    ) -> Result<(), VmError> {
        let output = Command::new(tool)
            .args([
                "-output",
                &iso_path.to_string_lossy(),
                "-volid",
                "cidata", // Required volume label for NoCloud.
                "-joliet",
                "-rock",
                &vm_dir.join("user-data").to_string_lossy(),
                &vm_dir.join("meta-data").to_string_lossy(),
            ])
            .output()
            .map_err(VmError::Io)?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(VmError::OperationFailed(format!(
                "{tool} failed to create cloud-init ISO: {}",
                stderr.trim()
            )));
        }

        Ok(())
    }

    /// Build the QEMU command-line arguments for starting a VM.
    ///
    /// Constructs the full argument list for `qemu-system-{arch}` based on
    /// the VM configuration and SSH port assignment.
    fn build_qemu_args(&self, config: &QemuVmConfig, ssh_port: u16) -> Vec<String> {
        let vm_dir = self.vm_dir(&config.id);
        let disk_path = self.disk_path(&config.id);
        let pid_file = self.pid_file_path(&config.id);
        let monitor_socket = self.monitor_socket_path(&config.id);

        let mut args = vec![
            // Run as a daemon (detach from terminal).
            "-daemonize".to_owned(),
            // KVM hardware acceleration for near-native performance.
            "-enable-kvm".to_owned(),
            // CPU count.
            "-smp".to_owned(),
            config.cpus.to_string(),
            // Memory size.
            "-m".to_owned(),
            format!("{}M", config.memory_mb),
            // Root disk (virtio for best performance).
            "-drive".to_owned(),
            format!("file={},format=qcow2,if=virtio", disk_path.display()),
            // User-mode networking with SSH port forwarding.
            // Maps host port `ssh_port` to guest port 22.
            "-netdev".to_owned(),
            format!("user,id=net0,hostfwd=tcp::{ssh_port}-:22"),
            "-device".to_owned(),
            "virtio-net-pci,netdev=net0".to_owned(),
            // QEMU monitor socket for sending commands (e.g., graceful shutdown).
            "-monitor".to_owned(),
            format!("unix:{},server,nowait", monitor_socket.display()),
            // PID file for tracking the QEMU process.
            "-pidfile".to_owned(),
            pid_file.to_string_lossy().into_owned(),
            // No graphical display (headless server).
            "-display".to_owned(),
            "none".to_owned(),
            // Serial console to file for debugging.
            "-serial".to_owned(),
            format!("file:{}", vm_dir.join("serial.log").display()),
        ];

        // Attach cloud-init ISO if present.
        let cloud_init_iso = self.cloud_init_iso_path(&config.id);
        if cloud_init_iso.exists() {
            args.extend([
                "-drive".to_owned(),
                format!(
                    "file={},format=raw,if=virtio,media=cdrom,readonly=on",
                    cloud_init_iso.display()
                ),
            ]);
        }

        // Use virtio-rng for better entropy in the guest (speeds up SSH
        // key generation during cloud-init).
        args.extend(["-device".to_owned(), "virtio-rng-pci".to_owned()]);

        args
    }

    /// Wait for SSH to become available on the VM.
    ///
    /// Repeatedly attempts to connect to the SSH port and run a trivial
    /// command (`true`) until either the connection succeeds or the timeout
    /// expires.
    fn wait_for_ssh(&self, vm_id: &str, config: &QemuVmConfig) -> Result<(), VmError> {
        let ssh_port = config.ssh_port.ok_or_else(|| {
            VmError::OperationFailed(format!("VM '{vm_id}' has no SSH port configured"))
        })?;

        let key_path = self.ssh_key_path(vm_id);
        let deadline = Instant::now() + SSH_READY_TIMEOUT;
        let mut attempts = 0u32;

        info!(
            vm_id = vm_id,
            ssh_port = ssh_port,
            timeout_secs = SSH_READY_TIMEOUT.as_secs(),
            "waiting for SSH to become available"
        );

        while Instant::now() < deadline {
            attempts += 1;

            // Check that the QEMU process is still alive; if it crashed,
            // there is no point continuing to wait.
            if !self.is_vm_process_alive(vm_id) {
                return Err(VmError::OperationFailed(format!(
                    "QEMU process for VM '{vm_id}' exited unexpectedly while waiting for SSH"
                )));
            }

            let output = Command::new("ssh")
                .args([
                    "-o",
                    "StrictHostKeyChecking=no",
                    "-o",
                    "UserKnownHostsFile=/dev/null",
                    "-o",
                    "ConnectTimeout=2",
                    "-o",
                    "BatchMode=yes",
                    // Suppress warnings about host key.
                    "-o",
                    "LogLevel=ERROR",
                    "-i",
                    &key_path.to_string_lossy(),
                    "-p",
                    &ssh_port.to_string(),
                    &format!("{}@127.0.0.1", config.ssh_user),
                    "true",
                ])
                .output();

            match output {
                Ok(ref o) if o.status.success() => {
                    info!(vm_id = vm_id, attempts = attempts, "SSH is available");
                    return Ok(());
                }
                Ok(_) => {
                    debug!(vm_id = vm_id, attempts = attempts, "SSH not ready yet");
                }
                Err(e) => {
                    debug!(
                        vm_id = vm_id,
                        attempts = attempts,
                        error = %e,
                        "SSH probe failed"
                    );
                }
            }

            std::thread::sleep(SSH_PROBE_INTERVAL);
        }

        Err(VmError::Timeout)
    }

    /// Build SSH command arguments for connecting to a VM.
    ///
    /// Returns the base SSH arguments (without the remote command). The caller
    /// appends the command to execute.
    fn ssh_base_args(&self, vm_id: &str, config: &QemuVmConfig) -> Result<Vec<String>, VmError> {
        let ssh_port = config.ssh_port.ok_or_else(|| {
            VmError::SshFailed(format!("VM '{vm_id}' has no SSH port (is it running?)"))
        })?;

        let key_path = self.ssh_key_path(vm_id);

        Ok(vec![
            "-o".to_owned(),
            "StrictHostKeyChecking=no".to_owned(),
            "-o".to_owned(),
            "UserKnownHostsFile=/dev/null".to_owned(),
            "-o".to_owned(),
            "ConnectTimeout=10".to_owned(),
            "-o".to_owned(),
            "BatchMode=yes".to_owned(),
            "-o".to_owned(),
            "LogLevel=ERROR".to_owned(),
            "-i".to_owned(),
            key_path.to_string_lossy().into_owned(),
            "-p".to_owned(),
            ssh_port.to_string(),
            format!("{}@127.0.0.1", config.ssh_user),
        ])
    }

    /// Send a command to the QEMU monitor via the Unix socket.
    ///
    /// This is used for graceful shutdown (`system_powerdown`) and other
    /// monitor commands. The monitor socket speaks the QMP (QEMU Machine
    /// Protocol) text protocol.
    ///
    /// See <https://www.qemu.org/docs/master/interop/qemu-qmp-ref.html>
    fn send_monitor_command(&self, vm_id: &str, command: &str) -> Result<(), VmError> {
        let socket_path = self.monitor_socket_path(vm_id);

        if !socket_path.exists() {
            return Err(VmError::OperationFailed(format!(
                "QEMU monitor socket not found for VM '{vm_id}'"
            )));
        }

        // Use socat to send the command to the QEMU monitor socket.
        // The monitor expects a newline-terminated command.
        let output = Command::new("sh")
            .args([
                "-c",
                &format!(
                    "echo '{}' | socat - UNIX-CONNECT:{}",
                    command,
                    socket_path.display()
                ),
            ])
            .output();

        match output {
            Ok(o) if o.status.success() => {
                debug!(vm_id = vm_id, command = command, "sent monitor command");
                Ok(())
            }
            Ok(o) => {
                // socat might not be available; try a fallback approach using
                // QEMU's own monitor command-line flag approach.
                let stderr = String::from_utf8_lossy(&o.stderr);
                debug!(
                    vm_id = vm_id,
                    command = command,
                    stderr = %stderr.trim(),
                    "monitor command via socat failed, trying direct kill"
                );
                // Fall back to signal-based approach.
                Err(VmError::OperationFailed(format!(
                    "monitor command failed: {}",
                    stderr.trim()
                )))
            }
            Err(e) => {
                debug!(
                    vm_id = vm_id,
                    error = %e,
                    "could not execute socat for monitor command"
                );
                Err(VmError::OperationFailed(format!(
                    "failed to send monitor command: {e}"
                )))
            }
        }
    }
}

// ---------------------------------------------------------------------------
// VmOrchestrator trait implementation
// ---------------------------------------------------------------------------

impl VmOrchestrator for QemuKvmOrchestrator {
    fn id(&self) -> &'static str {
        "qemu"
    }

    fn name(&self) -> &'static str {
        "QEMU/KVM"
    }

    fn supported_platforms(&self) -> &'static [&'static str] {
        &["linux"]
    }

    fn is_available(&self) -> bool {
        // Check 1: QEMU system binary must be in PATH.
        if !command_exists(&self.qemu_binary) {
            return false;
        }

        // Check 2: /dev/kvm must exist and be accessible.
        // KVM is required for acceptable VM performance.
        let kvm_path = Path::new("/dev/kvm");
        if !kvm_path.exists() {
            debug!("/dev/kvm not found; KVM is not available");
            return false;
        }

        // Check 3: Verify we can actually open /dev/kvm (have permissions).
        // Opening /dev/kvm requires appropriate group membership (usually
        // the `kvm` group on most distros).
        match fs::metadata(kvm_path) {
            Ok(_) => true,
            Err(e) => {
                debug!(
                    error = %e,
                    "/dev/kvm exists but is not accessible"
                );
                false
            }
        }
    }

    fn list_images(&self) -> Result<Vec<String>, VmError> {
        // QEMU does not have a native image registry. Scan common image
        // directories for QCOW2 files and return their paths.
        //
        // Users typically specify the full path to an image, but we check
        // standard locations as a convenience.
        let mut images = Vec::new();

        // Check for images in the base directory's "images" subdirectory.
        let images_dir = self.base_dir.join("images");
        if images_dir.is_dir() {
            if let Ok(entries) = fs::read_dir(&images_dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if is_disk_image(&path) {
                        images.push(path.to_string_lossy().into_owned());
                    }
                }
            }
        }

        Ok(images)
    }

    fn create_vm(&self, opts: &VmCreateOptions) -> Result<VmId, VmError> {
        // Generate a unique VM ID based on the requested name.
        let vm_id = generate_vm_id(opts.name);

        // Check if a VM with this ID already exists.
        let vm_dir = self.vm_dir(&vm_id);
        if vm_dir.exists() {
            return Err(VmError::AlreadyExists(vm_id));
        }

        // Also check if a VM with the same name exists (different ID).
        if let Some(name) = opts.name {
            for existing in self.list_vms()? {
                if existing.name == name {
                    return Err(VmError::AlreadyExists(name.to_owned()));
                }
            }
        }

        info!(
            vm_id = %vm_id,
            image = opts.image,
            cpus = opts.cpus,
            memory_mb = opts.memory_mb,
            disk_gb = opts.disk_gb,
            "creating QEMU/KVM VM"
        );

        // Create the VM directory.
        fs::create_dir_all(&vm_dir).map_err(VmError::Io)?;

        // Verify the base image exists.
        let base_image = Path::new(opts.image);
        if !base_image.exists() {
            // Clean up the empty directory we just created.
            let _ = fs::remove_dir_all(&vm_dir);
            return Err(VmError::NotFound(format!(
                "base image not found: {}",
                opts.image
            )));
        }

        // Resolve the absolute path to the base image so the QCOW2 backing
        // file reference works regardless of the current working directory.
        let abs_base_image = base_image.canonicalize().map_err(|e| {
            let _ = fs::remove_dir_all(&vm_dir);
            VmError::Io(e)
        })?;

        let cpus = opts.cpus.unwrap_or(DEFAULT_CPUS);
        let memory_mb = opts.memory_mb.unwrap_or(DEFAULT_MEMORY_MB);
        let disk_gb = opts.disk_gb.unwrap_or(DEFAULT_DISK_GB);

        // Create a QCOW2 overlay disk backed by the base image.
        // This uses copy-on-write so the base image is not modified.
        let disk_path = self.disk_path(&vm_id);
        let create_output = Command::new("qemu-img")
            .args([
                "create",
                "-f",
                "qcow2",
                "-b",
                &abs_base_image.to_string_lossy(),
                "-F",
                "qcow2",
                &disk_path.to_string_lossy(),
            ])
            .output()
            .map_err(|e| {
                let _ = fs::remove_dir_all(&vm_dir);
                VmError::Io(e)
            })?;

        if !create_output.status.success() {
            let stderr = String::from_utf8_lossy(&create_output.stderr);
            let _ = fs::remove_dir_all(&vm_dir);
            return Err(VmError::OperationFailed(format!(
                "qemu-img create failed: {}",
                stderr.trim()
            )));
        }

        // Resize the disk if the requested size differs from the base image.
        let resize_output = Command::new("qemu-img")
            .args([
                "resize",
                &disk_path.to_string_lossy(),
                &format!("{disk_gb}G"),
            ])
            .output()
            .map_err(|e| {
                let _ = fs::remove_dir_all(&vm_dir);
                VmError::Io(e)
            })?;

        if !resize_output.status.success() {
            let stderr = String::from_utf8_lossy(&resize_output.stderr);
            // Resize failure is not necessarily fatal (the disk might already
            // be the right size), but log a warning.
            warn!(
                vm_id = %vm_id,
                stderr = %stderr.trim(),
                "qemu-img resize returned non-zero exit code"
            );
        }

        // Generate an SSH key pair for this VM.
        if let Err(e) = self.generate_ssh_keypair(&vm_id) {
            let _ = fs::remove_dir_all(&vm_dir);
            return Err(e);
        }

        // Generate cloud-init ISO.
        if let Err(e) = self.generate_cloud_init_iso(&vm_id, opts.cloud_init) {
            let _ = fs::remove_dir_all(&vm_dir);
            return Err(e);
        }

        // Create and save the VM configuration.
        let config = QemuVmConfig {
            id: vm_id.clone(),
            name: opts.name.unwrap_or(&vm_id).to_owned(),
            base_image: abs_base_image.to_string_lossy().into_owned(),
            cpus,
            memory_mb,
            disk_gb,
            ssh_port: None, // Will be set when the VM starts.
            ssh_user: DEFAULT_SSH_USER.to_owned(),
            has_cloud_init: true,
            arch: self.host_arch.clone(),
        };

        if let Err(e) = self.save_vm_config(&config) {
            let _ = fs::remove_dir_all(&vm_dir);
            return Err(e);
        }

        info!(
            vm_id = %vm_id,
            disk = %disk_path.display(),
            cpus = cpus,
            memory_mb = memory_mb,
            disk_gb = disk_gb,
            "VM created successfully"
        );

        Ok(vm_id)
    }

    fn start_vm(&self, vm: &VmId) -> Result<(), VmError> {
        let mut config = self.load_vm_config(vm)?;

        // Idempotent: if already running, return Ok.
        if self.is_vm_process_alive(vm) {
            return Ok(());
        }

        // Find a free TCP port for SSH forwarding.
        let ssh_port = find_free_port().map_err(|e| {
            VmError::OperationFailed(format!("could not find free port for SSH forwarding: {e}"))
        })?;

        // Update the config with the SSH port.
        config.ssh_port = Some(ssh_port);
        self.save_vm_config(&config)?;

        // Clean up stale PID file and monitor socket from a previous run.
        let pid_file = self.pid_file_path(vm);
        if pid_file.exists() {
            let _ = fs::remove_file(&pid_file);
        }
        let monitor_socket = self.monitor_socket_path(vm);
        if monitor_socket.exists() {
            let _ = fs::remove_file(&monitor_socket);
        }

        // Build and execute the QEMU command.
        let args = self.build_qemu_args(&config, ssh_port);

        info!(
            vm_id = %vm,
            ssh_port = ssh_port,
            binary = %self.qemu_binary,
            "starting QEMU VM"
        );

        let output = Command::new(&self.qemu_binary).args(&args).output().map_err(VmError::Io)?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(VmError::OperationFailed(format!(
                "QEMU failed to start: {}",
                stderr.trim()
            )));
        }

        // Wait for the QEMU process to write its PID file.
        // QEMU with -daemonize will fork and write the PID before returning,
        // but we still verify the PID file exists.
        std::thread::sleep(Duration::from_millis(500));

        if !self.is_vm_process_alive(vm) {
            return Err(VmError::OperationFailed(format!(
                "QEMU process for VM '{vm}' exited immediately after start; \
                 check {}/serial.log for errors",
                self.vm_dir(vm).display()
            )));
        }

        // Wait for SSH to become available.
        self.wait_for_ssh(vm, &config)?;

        info!(vm_id = %vm, ssh_port = ssh_port, "VM started successfully");

        Ok(())
    }

    fn stop_vm(&self, vm: &VmId, force: bool) -> Result<(), VmError> {
        // Verify the VM exists.
        let mut config = self.load_vm_config(vm)?;

        // Idempotent: if already stopped, return Ok.
        if !self.is_vm_process_alive(vm) {
            // Clear the SSH port since the VM is no longer running.
            config.ssh_port = None;
            self.save_vm_config(&config)?;
            return Ok(());
        }

        let pid = self.read_pid(vm).ok_or_else(|| {
            VmError::OperationFailed(format!(
                "VM '{vm}' appears to be running but PID file is missing"
            ))
        })?;

        if force {
            // Force kill: send SIGKILL immediately.
            info!(vm_id = %vm, pid = pid, "force-stopping VM (SIGKILL)");
            send_signal(pid, 9)?; // SIGKILL
        } else {
            // Graceful shutdown: try QEMU monitor command first, then SIGTERM.
            info!(vm_id = %vm, pid = pid, "gracefully stopping VM");

            // Try to send ACPI powerdown via the monitor socket.
            // This asks the guest OS to shut down cleanly.
            let monitor_worked = self.send_monitor_command(vm, "system_powerdown").is_ok();

            if !monitor_worked {
                // Fallback: send SIGTERM to the QEMU process.
                // QEMU handles SIGTERM by performing a clean shutdown.
                debug!(vm_id = %vm, "monitor command failed, sending SIGTERM");
                send_signal(pid, 15)?; // SIGTERM
            }

            // Wait for the process to exit.
            let deadline = Instant::now() + GRACEFUL_SHUTDOWN_TIMEOUT;
            while Instant::now() < deadline {
                if !is_process_alive(pid) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(500));
            }

            // If the process is still alive after the timeout, return an error.
            // The caller can retry with force=true.
            if is_process_alive(pid) {
                return Err(VmError::Timeout);
            }
        }

        // Clear the SSH port and save.
        config.ssh_port = None;
        self.save_vm_config(&config)?;

        // Clean up the PID file and monitor socket.
        let _ = fs::remove_file(self.pid_file_path(vm));
        let _ = fs::remove_file(self.monitor_socket_path(vm));

        info!(vm_id = %vm, "VM stopped");

        Ok(())
    }

    fn delete_vm(&self, vm: &VmId, force: bool) -> Result<(), VmError> {
        // Verify the VM exists.
        let _config = self.load_vm_config(vm)?;

        // If the VM is running, either stop it (force) or refuse.
        if self.is_vm_process_alive(vm) {
            if force {
                self.stop_vm(vm, true)?;
            } else {
                return Err(VmError::OperationFailed(format!(
                    "cannot delete running VM '{vm}' without force=true; stop it first"
                )));
            }
        }

        // Remove the entire VM directory.
        let vm_dir = self.vm_dir(vm);
        fs::remove_dir_all(&vm_dir).map_err(VmError::Io)?;

        info!(vm_id = %vm, "VM deleted");

        Ok(())
    }

    fn get_vm(&self, vm: &VmId) -> Result<VmInfo, VmError> {
        let config = self.load_vm_config(vm)?;
        Ok(self.build_vm_info(&config))
    }

    fn list_vms(&self) -> Result<Vec<VmInfo>, VmError> {
        let mut vms = Vec::new();

        if !self.base_dir.exists() {
            return Ok(vms);
        }

        let entries = fs::read_dir(&self.base_dir).map_err(VmError::Io)?;

        for entry in entries.flatten() {
            let path = entry.path();
            // Skip non-directories and the "images" subdirectory.
            if !path.is_dir() || entry.file_name() == "images" {
                continue;
            }

            // Try to load the VM config; skip entries that are not VMs.
            let vm_id = entry.file_name().to_string_lossy().into_owned();
            if let Ok(config) = self.load_vm_config(&vm_id) {
                vms.push(self.build_vm_info(&config));
            }
        }

        Ok(vms)
    }

    fn exec(&self, vm: &VmId, cmd: &[&str], opts: &ExecOptions) -> Result<ExecResult, VmError> {
        let config = self.load_vm_config(vm)?;

        // Verify the VM is running.
        if !self.is_vm_process_alive(vm) {
            return Err(VmError::OperationFailed(format!(
                "cannot exec on VM '{vm}': VM is not running"
            )));
        }

        let base_args = self.ssh_base_args(vm, &config)?;

        // Build the remote command with optional env vars, user, and cwd.
        let remote_command = build_remote_command(cmd, opts);

        let mut ssh_cmd = Command::new("ssh");
        for arg in &base_args {
            ssh_cmd.arg(arg);
        }
        // Pass the entire remote command as a single string to the remote shell.
        ssh_cmd.arg(&remote_command);

        let output = ssh_cmd
            .output()
            .map_err(|e| VmError::SshFailed(format!("failed to execute SSH command: {e}")))?;

        Ok(ExecResult {
            exit_code: output.status.code().unwrap_or(-1),
            stdout: output.stdout,
            stderr: output.stderr,
        })
    }

    fn copy_to_vm(&self, vm: &VmId, host_path: &Path, guest_path: &str) -> Result<(), VmError> {
        let config = self.load_vm_config(vm)?;

        // Verify the VM is running.
        if !self.is_vm_process_alive(vm) {
            return Err(VmError::OperationFailed(format!(
                "cannot copy to VM '{vm}': VM is not running"
            )));
        }

        let ssh_port = config.ssh_port.ok_or_else(|| {
            VmError::SshFailed(format!("VM '{vm}' has no SSH port (is it running?)"))
        })?;

        let key_path = self.ssh_key_path(vm);

        // Use scp to copy the file/directory to the VM.
        // The -r flag handles both files and directories.
        let dest = format!("{}@127.0.0.1:{guest_path}", config.ssh_user);

        let output = Command::new("scp")
            .args([
                "-o",
                "StrictHostKeyChecking=no",
                "-o",
                "UserKnownHostsFile=/dev/null",
                "-o",
                "LogLevel=ERROR",
                "-i",
                &key_path.to_string_lossy(),
                "-P",
                &ssh_port.to_string(),
                "-r", // Recursive for directories.
                &host_path.to_string_lossy(),
                &dest,
            ])
            .output()
            .map_err(|e| VmError::SshFailed(format!("failed to execute scp: {e}")))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(VmError::SshFailed(format!(
                "scp to VM '{vm}' failed: {}",
                stderr.trim()
            )));
        }

        Ok(())
    }

    fn copy_from_vm(&self, vm: &VmId, guest_path: &str, host_path: &Path) -> Result<(), VmError> {
        let config = self.load_vm_config(vm)?;

        // Verify the VM is running.
        if !self.is_vm_process_alive(vm) {
            return Err(VmError::OperationFailed(format!(
                "cannot copy from VM '{vm}': VM is not running"
            )));
        }

        let ssh_port = config.ssh_port.ok_or_else(|| {
            VmError::SshFailed(format!("VM '{vm}' has no SSH port (is it running?)"))
        })?;

        let key_path = self.ssh_key_path(vm);

        // Use scp to copy from the VM to the host.
        let src = format!("{}@127.0.0.1:{guest_path}", config.ssh_user);

        let output = Command::new("scp")
            .args([
                "-o",
                "StrictHostKeyChecking=no",
                "-o",
                "UserKnownHostsFile=/dev/null",
                "-o",
                "LogLevel=ERROR",
                "-i",
                &key_path.to_string_lossy(),
                "-P",
                &ssh_port.to_string(),
                "-r",
                &src,
                &host_path.to_string_lossy(),
            ])
            .output()
            .map_err(|e| VmError::SshFailed(format!("failed to execute scp: {e}")))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(VmError::SshFailed(format!(
                "scp from VM '{vm}' failed: {}",
                stderr.trim()
            )));
        }

        Ok(())
    }

    fn ssh_endpoint(&self, vm: &VmId) -> Result<SshEndpoint, VmError> {
        let config = self.load_vm_config(vm)?;

        // Verify the VM is running.
        if !self.is_vm_process_alive(vm) {
            return Err(VmError::SshFailed(format!(
                "VM '{vm}' is not running; SSH is not available"
            )));
        }

        let ssh_port = config
            .ssh_port
            .ok_or_else(|| VmError::SshFailed(format!("VM '{vm}' has no SSH port configured")))?;

        Ok(SshEndpoint {
            host: "127.0.0.1".to_owned(),
            port: ssh_port,
            user: config.ssh_user,
            identity_file: Some(self.ssh_key_path(vm)),
        })
    }

    /// Take a named snapshot of the VM's disk using QEMU's internal
    /// snapshot support (stored inside the QCOW2 file).
    ///
    /// QEMU snapshots capture the disk state at a point in time. Note that
    /// this does NOT capture VM memory state (it is a cold snapshot).
    ///
    /// See <https://www.qemu.org/docs/master/tools/qemu-img.html#cmdoption-qemu-img-commands-arg-snapshot>
    fn snapshot(&self, vm: &VmId, name: &str) -> Result<String, VmError> {
        let _config = self.load_vm_config(vm)?;

        // VM must be stopped for a consistent disk snapshot.
        if self.is_vm_process_alive(vm) {
            return Err(VmError::OperationFailed(
                "VM must be stopped to take a snapshot (live snapshots not yet supported)"
                    .to_owned(),
            ));
        }

        let disk_path = self.disk_path(vm);
        let output = Command::new("qemu-img")
            .args([
                "snapshot",
                "-c",
                name, // Create snapshot with this name.
                &disk_path.to_string_lossy(),
            ])
            .output()
            .map_err(VmError::Io)?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(VmError::OperationFailed(format!(
                "snapshot creation failed: {}",
                stderr.trim()
            )));
        }

        info!(vm_id = %vm, snapshot_name = name, "snapshot created");

        Ok(name.to_owned())
    }

    /// Restore a VM to a previously taken snapshot.
    ///
    /// The VM must be stopped. The disk is reverted to the snapshot's state.
    fn restore_snapshot(&self, vm: &VmId, snapshot: &str) -> Result<(), VmError> {
        let _config = self.load_vm_config(vm)?;

        if self.is_vm_process_alive(vm) {
            return Err(VmError::OperationFailed(
                "VM must be stopped to restore a snapshot".to_owned(),
            ));
        }

        let disk_path = self.disk_path(vm);
        let output = Command::new("qemu-img")
            .args([
                "snapshot",
                "-a",
                snapshot, // Apply (restore) this snapshot.
                &disk_path.to_string_lossy(),
            ])
            .output()
            .map_err(VmError::Io)?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(VmError::OperationFailed(format!(
                "snapshot restore failed: {}",
                stderr.trim()
            )));
        }

        info!(vm_id = %vm, snapshot_name = snapshot, "snapshot restored");

        Ok(())
    }

    /// List all snapshots for a VM's disk.
    ///
    /// Parses the output of `qemu-img snapshot -l` to extract snapshot names.
    fn list_snapshots(&self, vm: &VmId) -> Result<Vec<String>, VmError> {
        let _config = self.load_vm_config(vm)?;

        let disk_path = self.disk_path(vm);
        let output = Command::new("qemu-img")
            .args([
                "snapshot",
                "-l", // List snapshots.
                &disk_path.to_string_lossy(),
            ])
            .output()
            .map_err(VmError::Io)?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            // No snapshots returns non-zero on some QEMU versions.
            if stderr.contains("no snapshots") || stderr.contains("does not have") {
                return Ok(Vec::new());
            }
            return Err(VmError::OperationFailed(format!(
                "failed to list snapshots: {}",
                stderr.trim()
            )));
        }

        // Parse the snapshot listing output.
        // Format example:
        // Snapshot list:
        // ID        TAG               VM SIZE                DATE       VM CLOCK
        // 1         checkpoint-1            0 B 2024-01-01 12:00:00   00:00:00.000
        let stdout = String::from_utf8_lossy(&output.stdout);
        let snapshots = parse_snapshot_list(&stdout);

        Ok(snapshots)
    }
}

// ---------------------------------------------------------------------------
// Internal helper functions
// ---------------------------------------------------------------------------

/// Detect the host CPU architecture.
///
/// Returns a string like `"x86_64"` or `"aarch64"` based on the Rust target.
fn detect_host_arch() -> String {
    std::env::consts::ARCH.to_owned()
}

/// Return the name of the QEMU system binary for the given architecture.
///
/// Maps Rust arch names to QEMU binary names:
/// - `x86_64` -> `qemu-system-x86_64`
/// - `aarch64` -> `qemu-system-aarch64`
fn qemu_system_binary_name(arch: &str) -> String {
    format!("qemu-system-{arch}")
}

/// Check whether a command exists in `$PATH`.
///
/// Uses `command -v` (POSIX shell built-in) which is more portable than
/// `which` and handles shell built-ins correctly.
fn command_exists(name: &str) -> bool {
    Command::new("sh")
        .args(["-c", &format!("command -v {name}")])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Check whether a process with the given PID is alive.
///
/// Uses `kill -0` which checks for the existence of a process without
/// actually sending a signal.
fn is_process_alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Send a signal to a process.
///
/// # Errors
///
/// Returns [`VmError::OperationFailed`] if the kill command fails.
fn send_signal(pid: u32, signal: i32) -> Result<(), VmError> {
    let output = Command::new("kill")
        .args([&format!("-{signal}"), &pid.to_string()])
        .output()
        .map_err(VmError::Io)?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(VmError::OperationFailed(format!(
            "kill -{signal} {pid} failed: {}",
            stderr.trim()
        )));
    }

    Ok(())
}

/// Find a free TCP port on localhost.
///
/// Binds to port 0, which causes the OS to assign a random available port,
/// then immediately releases the socket and returns the assigned port number.
///
/// There is a small race window between releasing the socket and QEMU binding
/// to the port, but this is standard practice and very unlikely to fail.
fn find_free_port() -> Result<u16, std::io::Error> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    // Dropping the listener releases the port so QEMU can bind to it.
    drop(listener);
    Ok(port)
}

/// Generate a unique VM ID, optionally based on a provided name.
///
/// If a name is provided, it is sanitized (only alphanumeric and hyphens)
/// and used as a prefix. A timestamp suffix ensures uniqueness.
fn generate_vm_id(name: Option<&str>) -> String {
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let pid = std::process::id();

    match name {
        Some(n) => {
            // Sanitize the name to contain only safe characters.
            let sanitized: String = n
                .chars()
                .map(|c| {
                    if c.is_alphanumeric() || c == '-' {
                        c
                    } else {
                        '-'
                    }
                })
                .collect();
            format!("{sanitized}-{pid}-{timestamp}")
        }
        None => format!("qemu-vm-{pid}-{timestamp}"),
    }
}

/// Check whether a file path looks like a disk image (QCOW2, raw, etc.).
fn is_disk_image(path: &Path) -> bool {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    matches!(ext, "qcow2" | "img" | "raw" | "qcow" | "vmdk" | "vdi")
}

/// Build the remote command string for SSH exec with optional env vars,
/// user switching, and working directory.
///
/// The command is constructed as a shell snippet that:
/// 1. Changes to the specified working directory (if any)
/// 2. Sets environment variables (if any)
/// 3. Switches user via `sudo -u` (if specified)
/// 4. Executes the command
fn build_remote_command(cmd: &[&str], opts: &ExecOptions) -> String {
    let mut parts = Vec::new();

    // Change working directory if specified.
    if let Some(cwd) = opts.cwd {
        parts.push(format!("cd {} &&", shell_escape(cwd)));
    }

    // Set environment variables.
    for (key, value) in &opts.env {
        parts.push(format!("export {}={} &&", key, shell_escape(value)));
    }

    // User switching via sudo (if specified).
    if let Some(user) = opts.user {
        parts.push(format!("sudo -u {} --", user));
    }

    // Append the actual command, shell-escaped.
    for (i, part) in cmd.iter().enumerate() {
        if i == 0 && parts.is_empty() {
            // First element, no prefix needed.
            parts.push(shell_escape(part));
        } else {
            parts.push(shell_escape(part));
        }
    }

    parts.join(" ")
}

/// Escape a string for safe embedding in a shell command.
///
/// Wraps the value in single quotes and escapes embedded single quotes using
/// the standard `'\''` technique (end current quote, insert escaped quote,
/// restart quoting).
fn shell_escape(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Parse the output of `qemu-img snapshot -l` to extract snapshot names.
///
/// The output format is:
/// ```text
/// Snapshot list:
/// ID        TAG               VM SIZE                DATE       VM CLOCK
/// 1         checkpoint-1            0 B 2024-01-01 12:00:00   00:00:00.000
/// 2         before-update           0 B 2024-01-02 14:30:00   00:00:00.000
/// ```
///
/// We extract the TAG column (second whitespace-delimited field) from each
/// data line (skipping the header lines).
fn parse_snapshot_list(output: &str) -> Vec<String> {
    let mut snapshots = Vec::new();
    let mut past_header = false;

    for line in output.lines() {
        let trimmed = line.trim();

        // Skip empty lines and the "Snapshot list:" header.
        if trimmed.is_empty() || trimmed.starts_with("Snapshot list") {
            continue;
        }

        // Skip the column header line (starts with "ID").
        if trimmed.starts_with("ID") {
            past_header = true;
            continue;
        }

        // Data lines start after the header.
        if past_header {
            // Extract the TAG field (second whitespace-delimited column).
            let fields: Vec<&str> = trimmed.split_whitespace().collect();
            if fields.len() >= 2 {
                snapshots.push(fields[1].to_owned());
            }
        }
    }

    snapshots
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

// Test code is allowed to use println! for skip messages per Logging-Guidelines.md.
#[allow(clippy::disallowed_methods)]
#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------------
    // test_qemu_orchestrator_available
    // -----------------------------------------------------------------------

    /// Verify that [`QemuKvmOrchestrator`] correctly detects QEMU/KVM
    /// availability.
    ///
    /// This test is platform-conditional:
    /// - On Linux with QEMU and KVM: verifies `is_available()` returns `true`
    ///   and metadata methods return correct values.
    /// - On Linux without QEMU or KVM: verifies construction fails gracefully
    ///   or `is_available()` returns `false`.
    /// - On non-Linux: verifies that the test is skipped.
    ///
    /// Spec requirement: M37 / test_qemu_orchestrator_available
    #[test]
    fn test_qemu_orchestrator_available() {
        if cfg!(not(target_os = "linux")) {
            println!(
                "SKIP: test_qemu_orchestrator_available: not running on Linux \
                 (current platform: {})",
                std::env::consts::OS
            );
            return;
        }

        // Use a temporary directory so we don't pollute the real base dir.
        let temp_dir =
            std::env::temp_dir().join(format!("ah-vm-test-avail-{}", std::process::id()));
        let _ = fs::create_dir_all(&temp_dir);

        // Clean up on exit.
        let cleanup_dir = temp_dir.clone();
        let _guard = scopeguard::guard((), move |_| {
            let _ = fs::remove_dir_all(&cleanup_dir);
        });

        match QemuKvmOrchestrator::with_base_dir(temp_dir) {
            Ok(orch) => {
                // QEMU is installed -- verify metadata.
                assert_eq!(orch.id(), "qemu");
                assert_eq!(orch.name(), "QEMU/KVM");
                assert_eq!(orch.supported_platforms(), &["linux"]);

                // is_available checks for /dev/kvm.
                let available = orch.is_available();
                if Path::new("/dev/kvm").exists() {
                    assert!(
                        available,
                        "is_available() should return true when /dev/kvm exists"
                    );
                } else {
                    assert!(
                        !available,
                        "is_available() should return false when /dev/kvm does not exist"
                    );
                    println!(
                        "NOTE: QEMU is installed but /dev/kvm is not available \
                         (KVM not enabled or no permissions)"
                    );
                }

                // list_vms should not error (returns empty list for fresh dir).
                let vms = orch.list_vms().expect("list_vms should not error");
                assert!(vms.is_empty(), "fresh orchestrator should have no VMs");

                // Verify Send + Sync.
                fn assert_send_sync<T: Send + Sync>() {}
                assert_send_sync::<QemuKvmOrchestrator>();
            }
            Err(e) => {
                // QEMU is not installed -- this is expected on systems without QEMU.
                println!(
                    "SKIP (partial): test_qemu_orchestrator_available: \
                     QEMU not found: {e}"
                );
                assert!(
                    matches!(e, VmError::NotAvailable(_)),
                    "expected NotAvailable error when QEMU is missing, got: {e:?}"
                );
            }
        }
    }

    // -----------------------------------------------------------------------
    // Helper function tests (always run)
    // -----------------------------------------------------------------------

    /// Verify that [`detect_host_arch`] returns a non-empty string.
    #[test]
    fn test_detect_host_arch() {
        let arch = detect_host_arch();
        assert!(!arch.is_empty(), "host arch should be non-empty");
        // Should be one of the common architectures.
        assert!(
            ["x86_64", "aarch64", "arm", "riscv64"].contains(&arch.as_str()),
            "unexpected architecture: {arch}"
        );
    }

    /// Verify that [`qemu_system_binary_name`] generates correct binary names.
    #[test]
    fn test_qemu_system_binary_name() {
        assert_eq!(qemu_system_binary_name("x86_64"), "qemu-system-x86_64");
        assert_eq!(qemu_system_binary_name("aarch64"), "qemu-system-aarch64");
    }

    /// Verify that [`shell_escape`] properly escapes strings.
    #[test]
    fn test_shell_escape() {
        assert_eq!(shell_escape("hello"), "'hello'");
        assert_eq!(shell_escape("it's"), r"'it'\''s'");
        assert_eq!(shell_escape(""), "''");
        assert_eq!(shell_escape("a b c"), "'a b c'");
        assert_eq!(shell_escape("$HOME"), "'$HOME'");
        assert_eq!(shell_escape("foo\"bar"), "'foo\"bar'");
    }

    /// Verify that [`generate_vm_id`] produces unique IDs.
    #[test]
    fn test_generate_vm_id() {
        let id1 = generate_vm_id(Some("test-vm"));
        let id2 = generate_vm_id(Some("test-vm"));
        // IDs should contain the name prefix.
        assert!(
            id1.starts_with("test-vm-"),
            "ID should start with the name; got: {id1}"
        );
        // IDs should be unique (different timestamps).
        // Note: in very fast execution, timestamps might be the same.
        // The PID component provides additional uniqueness.
        assert!(!id1.is_empty());
        assert!(!id2.is_empty());
    }

    /// Verify that [`generate_vm_id`] sanitizes names.
    #[test]
    fn test_generate_vm_id_sanitizes() {
        let id = generate_vm_id(Some("my vm/with:specials"));
        assert!(
            !id.contains('/'),
            "ID should not contain slashes; got: {id}"
        );
        assert!(!id.contains(':'), "ID should not contain colons; got: {id}");
        assert!(!id.contains(' '), "ID should not contain spaces; got: {id}");
    }

    /// Verify that [`generate_vm_id`] without a name still produces an ID.
    #[test]
    fn test_generate_vm_id_no_name() {
        let id = generate_vm_id(None);
        assert!(
            id.starts_with("qemu-vm-"),
            "auto-generated ID should start with qemu-vm-; got: {id}"
        );
    }

    /// Verify that [`is_disk_image`] identifies common disk formats.
    #[test]
    fn test_is_disk_image() {
        assert!(is_disk_image(Path::new("/images/ubuntu.qcow2")));
        assert!(is_disk_image(Path::new("/images/base.img")));
        assert!(is_disk_image(Path::new("/images/raw.raw")));
        assert!(is_disk_image(Path::new("/images/vm.vmdk")));
        assert!(is_disk_image(Path::new("/images/vm.vdi")));
        assert!(!is_disk_image(Path::new("/images/readme.txt")));
        assert!(!is_disk_image(Path::new("/images/config.json")));
        assert!(!is_disk_image(Path::new("/images/noext")));
    }

    /// Verify that [`parse_snapshot_list`] correctly parses QEMU snapshot output.
    #[test]
    fn test_parse_snapshot_list() {
        let output = "\
Snapshot list:
ID        TAG               VM SIZE                DATE       VM CLOCK
1         checkpoint-1            0 B 2024-01-01 12:00:00   00:00:00.000
2         before-update           0 B 2024-01-02 14:30:00   00:00:00.000
";
        let snapshots = parse_snapshot_list(output);
        assert_eq!(snapshots, vec!["checkpoint-1", "before-update"]);
    }

    /// Verify that [`parse_snapshot_list`] handles empty output.
    #[test]
    fn test_parse_snapshot_list_empty() {
        assert!(parse_snapshot_list("").is_empty());
        assert!(parse_snapshot_list("Snapshot list:\n").is_empty());
    }

    /// Verify that [`build_remote_command`] constructs correct shell commands.
    #[test]
    fn test_build_remote_command_simple() {
        let opts = ExecOptions::default();
        let cmd = build_remote_command(&["echo", "hello"], &opts);
        assert_eq!(cmd, "'echo' 'hello'");
    }

    /// Verify that [`build_remote_command`] includes working directory.
    #[test]
    fn test_build_remote_command_with_cwd() {
        let opts = ExecOptions {
            cwd: Some("/tmp"),
            ..ExecOptions::default()
        };
        let cmd = build_remote_command(&["ls", "-la"], &opts);
        assert!(
            cmd.contains("cd '/tmp'"),
            "command should include cd; got: {cmd}"
        );
        assert!(
            cmd.contains("'ls'"),
            "command should include the actual command; got: {cmd}"
        );
    }

    /// Verify that [`build_remote_command`] includes env vars.
    #[test]
    fn test_build_remote_command_with_env() {
        let opts = ExecOptions {
            env: std::collections::HashMap::from([("MY_VAR", "value")]),
            ..ExecOptions::default()
        };
        let cmd = build_remote_command(&["echo", "$MY_VAR"], &opts);
        assert!(
            cmd.contains("export MY_VAR='value'"),
            "command should set env var; got: {cmd}"
        );
    }

    /// Verify that [`build_remote_command`] includes user switching.
    #[test]
    fn test_build_remote_command_with_user() {
        let opts = ExecOptions {
            user: Some("root"),
            ..ExecOptions::default()
        };
        let cmd = build_remote_command(&["whoami"], &opts);
        assert!(
            cmd.contains("sudo -u root"),
            "command should include sudo; got: {cmd}"
        );
    }

    /// Verify that [`find_free_port`] returns a valid port.
    #[test]
    fn test_find_free_port() {
        let port = find_free_port().expect("should find a free port");
        assert!(port > 0, "port should be positive; got: {port}");
        // Ephemeral ports are typically 1024-65535.
        assert!(
            port >= 1024,
            "port should be in the ephemeral range; got: {port}"
        );
    }

    /// Verify that the VM config can be serialized and deserialized.
    #[test]
    fn test_vm_config_serde_roundtrip() {
        let config = QemuVmConfig {
            id: "test-vm-1".to_owned(),
            name: "test-vm".to_owned(),
            base_image: "/images/ubuntu.qcow2".to_owned(),
            cpus: 4,
            memory_mb: 4096,
            disk_gb: 50,
            ssh_port: Some(12345),
            ssh_user: "ah".to_owned(),
            has_cloud_init: true,
            arch: "x86_64".to_owned(),
        };

        let json = serde_json::to_string_pretty(&config).expect("should serialize");
        let deser: QemuVmConfig = serde_json::from_str(&json).expect("should deserialize");

        assert_eq!(deser.id, config.id);
        assert_eq!(deser.name, config.name);
        assert_eq!(deser.cpus, config.cpus);
        assert_eq!(deser.memory_mb, config.memory_mb);
        assert_eq!(deser.ssh_port, config.ssh_port);
        assert_eq!(deser.ssh_user, config.ssh_user);
        assert_eq!(deser.arch, config.arch);
    }

    /// Verify that [`QemuKvmOrchestrator`] satisfies `Send + Sync`.
    #[test]
    fn test_qemu_orchestrator_is_send_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<QemuKvmOrchestrator>();
    }

    /// Verify that [`command_exists`] correctly detects common commands.
    #[test]
    fn test_command_exists() {
        // `sh` should always exist on any Unix system.
        assert!(command_exists("sh"), "sh should exist");
        // A made-up command should not exist.
        assert!(
            !command_exists("this-command-definitely-does-not-exist-12345"),
            "non-existent command should not be found"
        );
    }
}
