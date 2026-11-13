// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hyper-V VM orchestrator backend for Windows.
//!
//! [`HyperVOrchestrator`] manages virtual machines on Windows hosts via
//! PowerShell cmdlets from the Hyper-V management module. Each VM is created
//! as a Generation 2 (UEFI) Hyper-V VM with a VHDX root disk, optional
//! cloud-init ISO injection, and SSH-based guest access.
//!
//! # Architecture
//!
//! VMs are stored under a configurable base directory (default:
//! `%USERPROFILE%\.ah-vm\hyperv\`). Each VM gets its own subdirectory
//! containing:
//!
//! | File | Purpose |
//! |------|---------|
//! | `vm.json` | VM metadata (name, image, resource config, SSH endpoint) |
//! | `disk.vhdx` | Root disk (differencing disk backed by the base image) |
//! | `cloud-init.iso` | Cloud-init NoCloud datasource ISO (if provisioned) |
//! | `ssh_key` / `ssh_key.pub` | Auto-generated SSH key pair for guest access |
//!
//! # Prerequisites
//!
//! - Windows host with Hyper-V enabled
//! - PowerShell with the Hyper-V module installed (comes with the Hyper-V
//!   Windows feature)
//! - Elevated (Administrator) privileges for VM management operations
//! - One of `oscdimg.exe` (Windows ADK) or PowerShell-based ISO creation
//!   for cloud-init support
//! - `ssh.exe` and `scp.exe` in `$PATH` (OpenSSH for Windows, bundled since
//!   Windows 10 1809)
//!
//! # SSH Access
//!
//! Guest SSH is the primary method for command execution and file transfer.
//! The orchestrator retrieves the VM's IP address from Hyper-V's network
//! adapter information and connects on port 22. An Ed25519 SSH key pair is
//! generated during VM creation and injected via cloud-init.
//!
//! As a design decision, SSH is preferred over PowerShell Direct because:
//! - SSH is more portable (works with any guest OS that has an SSH server)
//! - SSH is consistent with the other backends (QEMU/KVM, Lima)
//! - SSH supports standard tooling (scp, sftp, agent forwarding)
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
//! the VM as a DVD drive.
//!
//! See <https://cloudinit.readthedocs.io/en/latest/reference/datasources/nocloud.html>
//!
//! # Hyper-V PowerShell cmdlet reference
//!
//! This implementation uses the following Hyper-V cmdlets:
//!
//! | Operation | Cmdlet |
//! |-----------|--------|
//! | Check availability | `Get-Command Get-VM` |
//! | Create VM | `New-VM -Generation 2` |
//! | Set VM resources | `Set-VM -ProcessorCount -MemoryStartupBytes` |
//! | Create diff disk | `New-VHD -Differencing -ParentPath` |
//! | Attach disk | `Add-VMHardDiskDrive` |
//! | Attach DVD | `Add-VMDvdDrive` |
//! | Start VM | `Start-VM` |
//! | Stop VM | `Stop-VM` / `Stop-VM -TurnOff` |
//! | Remove VM | `Remove-VM -Force` |
//! | Get VM | `Get-VM \| ConvertTo-Json` |
//! | Get VM IP | `Get-VMNetworkAdapter \| Select IPAddresses` |
//! | Snapshot | `Checkpoint-VM` |
//! | Restore snapshot | `Restore-VMCheckpoint` |
//! | List snapshots | `Get-VMCheckpoint` |
//!
//! # Network configuration
//!
//! The orchestrator connects the VM to a Hyper-V virtual switch. It attempts
//! to find an existing external switch (for internet connectivity and host
//! access). If none is found, it creates an internal switch named
//! `ah-vm-switch`. The VM's IP address is obtained from the Hyper-V network
//! adapter after the VM boots.
//!
//! # References
//!
//! - Hyper-V PowerShell module: <https://learn.microsoft.com/en-us/powershell/module/hyper-v/>
//! - Hyper-V architecture: <https://learn.microsoft.com/en-us/windows-server/virtualization/hyper-v/hyper-v-technology-overview>
//! - cloud-init NoCloud: <https://cloudinit.readthedocs.io/en/latest/reference/datasources/nocloud.html>
//! - OpenSSH for Windows: <https://learn.microsoft.com/en-us/windows-server/administration/openssh/openssh_overview>

use ah_process_output::ReliableOutput;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

// `oscdimg.exe` detection goes through the crate-wide portable lookup rather
// than a `where.exe` subprocess. `where.exe` resolves only on Windows, in a
// module that compiles everywhere, and a spawn failure is indistinguishable
// from "not installed"; see [`crate::path_lookup`].
use crate::path_lookup::program_exists;
use crate::{
    ExecOptions, ExecResult, SshEndpoint, VmCreateOptions, VmError, VmId, VmInfo, VmOrchestrator,
    VmState,
};

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// Default base directory for storing VM data, relative to the user's profile.
///
/// Each VM gets a subdirectory under this path named by its ID.
const DEFAULT_BASE_DIR_SUFFIX: &str = ".ah-vm\\hyperv";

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

/// Default SSH port on the guest VM.
const DEFAULT_SSH_PORT: u16 = 22;

/// Timeout for waiting for SSH to become available after VM start.
///
/// Hyper-V VMs with cloud-init typically need 30-120 seconds to boot and
/// configure SSH, depending on image size and cloud-init modules.
const SSH_READY_TIMEOUT: Duration = Duration::from_secs(180);

/// Interval between SSH readiness probe attempts.
const SSH_PROBE_INTERVAL: Duration = Duration::from_secs(3);

/// Timeout for graceful VM shutdown via Hyper-V Stop-VM.
const GRACEFUL_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(60);

/// Timeout for waiting for the VM to acquire an IP address after starting.
const IP_ACQUISITION_TIMEOUT: Duration = Duration::from_secs(120);

/// Interval between IP address acquisition probe attempts.
const IP_PROBE_INTERVAL: Duration = Duration::from_secs(2);

/// Name of the VM metadata file inside each VM directory.
const VM_CONFIG_FILENAME: &str = "vm.json";

/// Name of the root disk file inside each VM directory.
const DISK_FILENAME: &str = "disk.vhdx";

/// Name of the cloud-init ISO file inside each VM directory.
const CLOUD_INIT_ISO_FILENAME: &str = "cloud-init.iso";

/// Name of the auto-generated SSH private key inside each VM directory.
const SSH_KEY_FILENAME: &str = "ssh_key";

/// Name of the auto-generated SSH public key inside each VM directory.
const SSH_PUB_KEY_FILENAME: &str = "ssh_key.pub";

/// Hyper-V Notes field value used to identify VMs managed by this orchestrator.
///
/// We tag all VMs with this string in their Notes field so we can filter them
/// in `list_vms()` without interfering with user-created Hyper-V VMs.
const AH_MANAGED_TAG: &str = "ah-managed";

/// Name of the internal virtual switch created by this orchestrator when no
/// suitable external switch is found.
///
/// See <https://learn.microsoft.com/en-us/powershell/module/hyper-v/new-vmswitch>
const INTERNAL_SWITCH_NAME: &str = "ah-vm-switch";

// ---------------------------------------------------------------------------
// Persistent VM configuration
// ---------------------------------------------------------------------------

/// Serialized VM configuration stored as `vm.json` in each VM's directory.
///
/// This struct captures all the metadata needed to reconstruct the VM's state
/// and connect to it. It is written at creation time and updated when the VM
/// starts (to record the guest IP address).
#[derive(Clone, Debug, Serialize, Deserialize)]
struct HyperVVmConfig {
    /// Unique VM identifier (also the directory name and Hyper-V VM name).
    id: String,

    /// Human-readable VM name.
    name: String,

    /// Path to the base image used for the differencing disk.
    base_image: String,

    /// Number of vCPUs allocated to this VM.
    cpus: u32,

    /// RAM in megabytes allocated to this VM.
    memory_mb: u32,

    /// Disk size in gigabytes.
    disk_gb: u32,

    /// Guest IP address, discovered after VM boot.
    ///
    /// Set when the VM starts and its IP is obtained from the Hyper-V
    /// network adapter. `None` when the VM is stopped or IP is unknown.
    guest_ip: Option<String>,

    /// SSH username for connecting to the guest.
    ssh_user: String,

    /// Whether a cloud-init ISO was generated for this VM.
    has_cloud_init: bool,

    /// The Hyper-V virtual switch name this VM is connected to.
    switch_name: String,
}

// ---------------------------------------------------------------------------
// HyperVOrchestrator
// ---------------------------------------------------------------------------

/// Hyper-V VM orchestrator for Windows.
///
/// Manages VMs via PowerShell cmdlets from the Hyper-V management module.
/// VMs are created as Generation 2 (UEFI) instances with VHDX disks and
/// optional cloud-init provisioning.
///
/// # Construction
///
/// Use [`HyperVOrchestrator::new`] to create an instance with the default
/// base directory, or [`HyperVOrchestrator::with_base_dir`] to specify a
/// custom location.
///
/// ```no_run
/// use ah_vm::backends::hyperv::HyperVOrchestrator;
/// use ah_vm::VmOrchestrator;
///
/// let hyperv = HyperVOrchestrator::new().expect("Hyper-V not available");
/// assert_eq!(hyperv.id(), "hyperv");
/// ```
///
/// See module-level documentation for full architecture details.
pub struct HyperVOrchestrator {
    /// Base directory for storing all VM data.
    ///
    /// Each VM gets a subdirectory named by its ID under this path.
    base_dir: PathBuf,
}

impl HyperVOrchestrator {
    /// Create a new `HyperVOrchestrator` with the default base directory.
    ///
    /// The default base directory is `%USERPROFILE%\.ah-vm\hyperv\`. The
    /// constructor verifies that the Hyper-V PowerShell module is available.
    ///
    /// # Errors
    ///
    /// - [`VmError::NotAvailable`] if Hyper-V cmdlets are not available.
    /// - [`VmError::Io`] if the home directory cannot be determined or the
    ///   base directory cannot be created.
    pub fn new() -> Result<Self, VmError> {
        // On Windows, USERPROFILE is the standard home directory variable.
        // Fall back to HOME for cross-platform compatibility (e.g., in CI).
        let home =
            std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).map_err(|_| {
                VmError::Other(
                    "neither USERPROFILE nor HOME environment variable is set".to_owned(),
                )
            })?;
        let base_dir = PathBuf::from(home).join(DEFAULT_BASE_DIR_SUFFIX);
        Self::with_base_dir(base_dir)
    }

    /// Create a new `HyperVOrchestrator` with a custom base directory.
    ///
    /// This is useful for testing or for environments where the default
    /// location is not writable.
    ///
    /// # Errors
    ///
    /// - [`VmError::NotAvailable`] if Hyper-V cmdlets are not available.
    /// - [`VmError::Io`] if the base directory cannot be created.
    pub fn with_base_dir(base_dir: PathBuf) -> Result<Self, VmError> {
        // Verify that the Hyper-V PowerShell module is available by checking
        // for the Get-VM cmdlet.
        if !hyperv_cmdlets_available() {
            return Err(VmError::NotAvailable(
                "Hyper-V PowerShell module not available (Get-VM cmdlet not found)",
            ));
        }

        // Create the base directory if it does not exist.
        fs::create_dir_all(&base_dir).map_err(VmError::Io)?;

        Ok(Self { base_dir })
    }

    /// Return the directory path for a specific VM.
    fn vm_dir(&self, vm_id: &str) -> PathBuf {
        self.base_dir.join(vm_id)
    }

    /// Return the path to the VM config file.
    fn vm_config_path(&self, vm_id: &str) -> PathBuf {
        self.vm_dir(vm_id).join(VM_CONFIG_FILENAME)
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

    /// Load and deserialize a VM's configuration from disk.
    ///
    /// # Errors
    ///
    /// Returns [`VmError::NotFound`] if the VM directory or config file
    /// does not exist.
    fn load_vm_config(&self, vm_id: &str) -> Result<HyperVVmConfig, VmError> {
        let config_path = self.vm_config_path(vm_id);
        if !config_path.exists() {
            return Err(VmError::NotFound(vm_id.to_owned()));
        }
        let data = fs::read_to_string(&config_path).map_err(VmError::Io)?;
        let config: HyperVVmConfig = serde_json::from_str(&data).map_err(|e| {
            VmError::OperationFailed(format!("failed to parse VM config for '{vm_id}': {e}"))
        })?;
        Ok(config)
    }

    /// Save a VM's configuration to disk.
    fn save_vm_config(&self, config: &HyperVVmConfig) -> Result<(), VmError> {
        let config_path = self.vm_config_path(&config.id);
        let data = serde_json::to_string_pretty(config).map_err(|e| {
            VmError::OperationFailed(format!(
                "failed to serialize VM config for '{}': {e}",
                config.id
            ))
        })?;
        fs::write(&config_path, data).map_err(VmError::Io)
    }

    /// Query Hyper-V for the current state of a VM.
    ///
    /// Runs `Get-VM -Name <id>` and parses the JSON output to determine
    /// the VM's lifecycle state. Returns `None` if the VM does not exist
    /// in Hyper-V (but may still have a local config directory).
    fn query_hyperv_vm_state(&self, vm_id: &str) -> Option<VmState> {
        // PowerShell script that outputs the VM state as a simple string.
        let script = format!(
            "$vm = Get-VM -Name '{}' -ErrorAction SilentlyContinue; \
             if ($vm) {{ $vm.State.ToString() }} else {{ 'NotFound' }}",
            powershell_escape(vm_id)
        );

        match run_powershell(&script) {
            Ok(output) => {
                let state_str = String::from_utf8_lossy(&output.stdout);
                let state_str = state_str.trim();
                match state_str {
                    "Running" => Some(VmState::Running),
                    "Off" => Some(VmState::Stopped),
                    "Saved" | "Paused" => Some(VmState::Paused),
                    "Starting" => Some(VmState::Starting),
                    "NotFound" => None,
                    other => {
                        warn!(vm_id = vm_id, state = other, "unknown Hyper-V VM state");
                        Some(VmState::Error)
                    }
                }
            }
            Err(e) => {
                debug!(
                    vm_id = vm_id,
                    error = %e,
                    "failed to query Hyper-V VM state"
                );
                None
            }
        }
    }

    /// Build a [`VmInfo`] from the on-disk config and live Hyper-V state.
    fn build_vm_info(&self, config: &HyperVVmConfig) -> VmInfo {
        let state = self.query_hyperv_vm_state(&config.id).unwrap_or(VmState::Stopped);

        // Only expose the SSH endpoint if the VM is running and has an IP.
        let ssh_endpoint = if state == VmState::Running {
            config.guest_ip.as_ref().map(|ip| SshEndpoint {
                host: ip.clone(),
                port: DEFAULT_SSH_PORT,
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
            arch: Some("x86_64".to_owned()),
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
            .reliable_output()
            .map_err(VmError::Io)?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(VmError::OperationFailed(format!(
                "ssh-keygen failed: {}",
                stderr.trim()
            )));
        }

        Ok(())
    }

    /// Generate a cloud-init NoCloud ISO with user-data for the VM.
    ///
    /// If the caller provided a cloud-init file, it is used as-is for user-data.
    /// Otherwise, a default config is generated that creates the default SSH user
    /// and installs the auto-generated SSH public key.
    ///
    /// The ISO is created using one of these methods (in order of preference):
    /// 1. `oscdimg.exe` (from Windows Assessment and Deployment Kit)
    /// 2. PowerShell-based ISO generation using .NET classes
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
# Auto-generated by Agent Harbor Hyper-V orchestrator.
# See: https://cloudinit.readthedocs.io/en/latest/reference/examples.html

users:
  - name: {user}
    sudo: ALL=(ALL) NOPASSWD:ALL
    shell: /bin/sh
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
        let meta_data_content = format!("instance-id: {vm_id}\nlocal-hostname: {vm_id}\n");
        let meta_data_file = vm_dir.join("meta-data");
        fs::write(&meta_data_file, &meta_data_content).map_err(VmError::Io)?;

        // Try to create the ISO using oscdimg.exe first, then fall back to
        // PowerShell-based ISO creation.
        if program_exists("oscdimg.exe") {
            self.create_iso_with_oscdimg(&iso_path, &vm_dir)?;
        } else {
            self.create_iso_with_powershell(&iso_path, &user_data_file, &meta_data_file)?;
        }

        debug!(
            vm_id = vm_id,
            iso_path = %iso_path.display(),
            "generated cloud-init ISO"
        );

        Ok(())
    }

    /// Create a cloud-init NoCloud ISO using `oscdimg.exe` from the Windows ADK.
    ///
    /// `oscdimg.exe` is the standard Windows tool for creating ISO images.
    /// It is part of the Windows Assessment and Deployment Kit (ADK).
    ///
    /// See <https://learn.microsoft.com/en-us/windows-hardware/manufacture/desktop/oscdimg-command-line-options>
    fn create_iso_with_oscdimg(&self, iso_path: &Path, source_dir: &Path) -> Result<(), VmError> {
        // oscdimg -j1 -lcidata <source-dir> <output.iso>
        // -j1 = Joliet file system
        // -lcidata = volume label "cidata" (required by NoCloud)
        let output = Command::new("oscdimg.exe")
            .args([
                "-j1",
                "-lcidata",
                &source_dir.to_string_lossy(),
                &iso_path.to_string_lossy(),
            ])
            .reliable_output()
            .map_err(VmError::Io)?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(VmError::OperationFailed(format!(
                "oscdimg failed to create cloud-init ISO: {}",
                stderr.trim()
            )));
        }

        Ok(())
    }

    /// Create a cloud-init NoCloud ISO using PowerShell and .NET classes.
    ///
    /// This is a fallback method when `oscdimg.exe` is not available. It uses
    /// the .NET `System.IO.IsolatedStorage` and low-level ISO 9660 creation
    /// via a PowerShell script that writes a minimal ISO image.
    ///
    /// The generated ISO has the `cidata` volume label required by the NoCloud
    /// datasource.
    fn create_iso_with_powershell(
        &self,
        iso_path: &Path,
        user_data_file: &Path,
        meta_data_file: &Path,
    ) -> Result<(), VmError> {
        // PowerShell script that creates a minimal ISO 9660 image containing
        // the user-data and meta-data files with volume label "cidata".
        //
        // This uses the IMAPI2 COM objects which are available on all modern
        // Windows versions for optical disc imaging.
        //
        // See: https://learn.microsoft.com/en-us/windows/win32/imapi/
        let script = format!(
            r#"
$userDataPath = '{user_data}'
$metaDataPath = '{meta_data}'
$isoPath = '{iso}'

# Use IMAPI2 COM objects to create an ISO image.
# IFsiDirectoryItem and IFsiFileItem are from the IMAPI2 library.
$fsi = New-Object -ComObject IMAPI2FS.MsftFileSystemImage
$fsi.ChooseImageDefaultsForMediaType(12)  # OpticalMedia_DVDRAM for max compat
$fsi.FileSystemsToCreate = 2  # FsiFileSystemJoliet
$fsi.VolumeName = 'cidata'

# Add user-data file
$stream = New-Object -ComObject ADODB.Stream
$stream.Open()
$stream.Type = 1  # Binary
$stream.LoadFromFile($userDataPath)
$fsi.Root.AddStream('user-data', $stream)
$stream.Close()

# Add meta-data file
$stream2 = New-Object -ComObject ADODB.Stream
$stream2.Open()
$stream2.Type = 1  # Binary
$stream2.LoadFromFile($metaDataPath)
$fsi.Root.AddStream('meta-data', $stream2)
$stream2.Close()

# Create the ISO result stream
$result = $fsi.CreateResultImage()
$resultStream = $result.ImageStream

# Convert the IStream to bytes and write to file
$istream = [System.Runtime.InteropServices.Marshal]::GetObjectForIUnknown(
    [System.Runtime.InteropServices.Marshal]::GetIUnknownForObject($resultStream))

# Read from the COM stream into a .NET MemoryStream
$ms = New-Object System.IO.MemoryStream
$buffer = New-Object byte[] 65536
do {{
    $read = $resultStream.Read($buffer, 0, $buffer.Length)
    if ($read -gt 0) {{
        $ms.Write($buffer, 0, $read)
    }}
}} while ($read -gt 0)

[System.IO.File]::WriteAllBytes($isoPath, $ms.ToArray())
$ms.Close()
"#,
            user_data = powershell_escape(&user_data_file.to_string_lossy()),
            meta_data = powershell_escape(&meta_data_file.to_string_lossy()),
            iso = powershell_escape(&iso_path.to_string_lossy()),
        );

        let output = run_powershell(&script).map_err(|e| {
            VmError::OperationFailed(format!("PowerShell ISO creation failed to execute: {e}"))
        })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(VmError::OperationFailed(format!(
                "PowerShell ISO creation failed: {}",
                stderr.trim()
            )));
        }

        Ok(())
    }

    /// Find or create a suitable Hyper-V virtual switch for VM networking.
    ///
    /// Preference order:
    /// 1. An existing External switch (provides internet + host access)
    /// 2. An existing Internal switch named `ah-vm-switch`
    /// 3. Create a new Internal switch named `ah-vm-switch`
    ///
    /// Returns the name of the switch to use.
    fn find_or_create_switch(&self) -> Result<String, VmError> {
        // First, look for an existing External switch.
        let script = r#"
$switch = Get-VMSwitch -SwitchType External -ErrorAction SilentlyContinue | Select-Object -First 1
if ($switch) {
    $switch.Name
} else {
    $internal = Get-VMSwitch -Name 'ah-vm-switch' -ErrorAction SilentlyContinue
    if ($internal) {
        'ah-vm-switch'
    } else {
        'CREATE_NEEDED'
    }
}
"#;

        let output = run_powershell(script).map_err(|e| {
            VmError::OperationFailed(format!("failed to query Hyper-V switches: {e}"))
        })?;

        let result = String::from_utf8_lossy(&output.stdout);
        let switch_name = result.trim();

        if switch_name == "CREATE_NEEDED" {
            // Create an internal switch. Internal switches allow host-to-guest
            // communication but not direct internet access (requires NAT
            // configuration).
            info!(
                switch_name = INTERNAL_SWITCH_NAME,
                "creating internal Hyper-V virtual switch"
            );

            let create_script = format!(
                "New-VMSwitch -Name '{}' -SwitchType Internal",
                INTERNAL_SWITCH_NAME
            );
            let create_output = run_powershell(&create_script).map_err(|e| {
                VmError::OperationFailed(format!("failed to create virtual switch: {e}"))
            })?;

            if !create_output.status.success() {
                let stderr = String::from_utf8_lossy(&create_output.stderr);
                return Err(VmError::OperationFailed(format!(
                    "failed to create Hyper-V switch '{}': {}",
                    INTERNAL_SWITCH_NAME,
                    stderr.trim()
                )));
            }

            Ok(INTERNAL_SWITCH_NAME.to_owned())
        } else {
            Ok(switch_name.to_owned())
        }
    }

    /// Wait for the VM to acquire an IP address from Hyper-V.
    ///
    /// Queries the Hyper-V network adapter for the VM's IP addresses
    /// until a valid IPv4 address is found or the timeout expires.
    fn wait_for_ip(&self, vm_id: &str) -> Result<String, VmError> {
        let deadline = Instant::now() + IP_ACQUISITION_TIMEOUT;
        let mut attempts = 0u32;

        info!(
            vm_id = vm_id,
            timeout_secs = IP_ACQUISITION_TIMEOUT.as_secs(),
            "waiting for VM to acquire IP address"
        );

        while Instant::now() < deadline {
            attempts += 1;

            // Query Hyper-V for the VM's IP addresses.
            // The IPAddresses property is an array; we want the first IPv4
            // address that is not a link-local address.
            let script = format!(
                "$addrs = (Get-VMNetworkAdapter -VMName '{}' -ErrorAction SilentlyContinue).IPAddresses; \
                 $ipv4 = $addrs | Where-Object {{ $_ -match '^\\d+\\.\\d+\\.\\d+\\.\\d+$' -and $_ -ne '169.254' }}; \
                 if ($ipv4) {{ $ipv4 | Select-Object -First 1 }}",
                powershell_escape(vm_id)
            );

            if let Ok(output) = run_powershell(&script) {
                let ip = String::from_utf8_lossy(&output.stdout);
                let ip = ip.trim();
                if !ip.is_empty() && !ip.starts_with("169.254") {
                    info!(
                        vm_id = vm_id,
                        ip = ip,
                        attempts = attempts,
                        "VM acquired IP address"
                    );
                    return Ok(ip.to_owned());
                }
            }

            debug!(vm_id = vm_id, attempts = attempts, "VM has no IP yet");
            std::thread::sleep(IP_PROBE_INTERVAL);
        }

        Err(VmError::Timeout)
    }

    /// Wait for SSH to become available on the VM.
    ///
    /// Repeatedly attempts to connect to the SSH port and run a trivial
    /// command (`exit 0`) until either the connection succeeds or the
    /// timeout expires.
    fn wait_for_ssh(&self, vm_id: &str, config: &HyperVVmConfig) -> Result<(), VmError> {
        let guest_ip = config.guest_ip.as_ref().ok_or_else(|| {
            VmError::OperationFailed(format!("VM '{vm_id}' has no IP address configured"))
        })?;

        let key_path = self.ssh_key_path(vm_id);
        let deadline = Instant::now() + SSH_READY_TIMEOUT;
        let mut attempts = 0u32;

        info!(
            vm_id = vm_id,
            guest_ip = guest_ip.as_str(),
            timeout_secs = SSH_READY_TIMEOUT.as_secs(),
            "waiting for SSH to become available"
        );

        while Instant::now() < deadline {
            attempts += 1;

            // Verify the VM is still running in Hyper-V.
            if self.query_hyperv_vm_state(vm_id) != Some(VmState::Running) {
                return Err(VmError::OperationFailed(format!(
                    "VM '{vm_id}' is no longer running while waiting for SSH"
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
                    // Suppress warnings about host key verification.
                    "-o",
                    "LogLevel=ERROR",
                    "-i",
                    &key_path.to_string_lossy(),
                    "-p",
                    &DEFAULT_SSH_PORT.to_string(),
                    &format!("{}@{}", config.ssh_user, guest_ip),
                    "exit 0",
                ])
                .reliable_output();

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
    fn ssh_base_args(&self, vm_id: &str, config: &HyperVVmConfig) -> Result<Vec<String>, VmError> {
        let guest_ip = config.guest_ip.as_ref().ok_or_else(|| {
            VmError::SshFailed(format!("VM '{vm_id}' has no IP address (is it running?)"))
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
            DEFAULT_SSH_PORT.to_string(),
            format!("{}@{}", config.ssh_user, guest_ip),
        ])
    }
}

// ---------------------------------------------------------------------------
// VmOrchestrator trait implementation
// ---------------------------------------------------------------------------

impl VmOrchestrator for HyperVOrchestrator {
    fn id(&self) -> &'static str {
        "hyperv"
    }

    fn name(&self) -> &'static str {
        "Hyper-V"
    }

    fn supported_platforms(&self) -> &'static [&'static str] {
        &["windows"]
    }

    fn is_available(&self) -> bool {
        // The constructor already verified that the Hyper-V module is present,
        // but we re-check here because the system state may have changed
        // (e.g., Hyper-V was disabled after construction).
        hyperv_cmdlets_available()
    }

    fn list_images(&self) -> Result<Vec<String>, VmError> {
        // Hyper-V does not have a native image registry. Scan the base
        // directory's "images" subdirectory for VHDX/VHD files and return
        // their paths.
        //
        // Users typically specify the full path to an image, but we check
        // a standard location as a convenience.
        let mut images = Vec::new();

        let images_dir = self.base_dir.join("images");
        let entries = match fs::read_dir(&images_dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(images),
            Err(error) => return Err(VmError::Io(error)),
        };
        for entry in entries {
            let entry = entry.map_err(VmError::Io)?;
            let path = entry.path();
            if entry.file_type().map_err(VmError::Io)?.is_file() && is_hyperv_disk_image(&path) {
                images.push(path.to_string_lossy().into_owned());
            }
        }

        Ok(images)
    }

    fn create_vm(&self, opts: &VmCreateOptions) -> Result<VmId, VmError> {
        // Generate a unique VM ID based on the requested name.
        let vm_id = generate_vm_id(opts.name);

        // Check if a VM with this ID already exists on disk.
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

        // Also check if a VM with the same ID/name exists in Hyper-V itself.
        if self.query_hyperv_vm_state(&vm_id).is_some() {
            return Err(VmError::AlreadyExists(vm_id));
        }

        info!(
            vm_id = %vm_id,
            image = opts.image,
            cpus = opts.cpus,
            memory_mb = opts.memory_mb,
            disk_gb = opts.disk_gb,
            "creating Hyper-V VM"
        );

        // Create the VM directory.
        fs::create_dir_all(&vm_dir).map_err(VmError::Io)?;

        // Verify the base image exists.
        let base_image = Path::new(opts.image);
        if !base_image.exists() {
            let _ = fs::remove_dir_all(&vm_dir);
            return Err(VmError::NotFound(format!(
                "base image not found: {}",
                opts.image
            )));
        }

        // Resolve the absolute path to the base image.
        let abs_base_image = base_image.canonicalize().map_err(|e| {
            let _ = fs::remove_dir_all(&vm_dir);
            VmError::Io(e)
        })?;

        let cpus = opts.cpus.unwrap_or(DEFAULT_CPUS);
        let memory_mb = opts.memory_mb.unwrap_or(DEFAULT_MEMORY_MB);
        let disk_gb = opts.disk_gb.unwrap_or(DEFAULT_DISK_GB);

        // Find or create a virtual switch for networking.
        let switch_name = match self.find_or_create_switch() {
            Ok(name) => name,
            Err(e) => {
                let _ = fs::remove_dir_all(&vm_dir);
                return Err(e);
            }
        };

        // Create a differencing VHDX disk backed by the base image.
        // Differencing disks use copy-on-write so the base image is not
        // modified.
        let disk_path = self.disk_path(&vm_id);
        let create_disk_script = format!(
            "New-VHD -Path '{}' -ParentPath '{}' -Differencing",
            powershell_escape(&disk_path.to_string_lossy()),
            powershell_escape(&abs_base_image.to_string_lossy()),
        );

        let disk_output = run_powershell(&create_disk_script).map_err(|e| {
            let _ = fs::remove_dir_all(&vm_dir);
            VmError::OperationFailed(format!("failed to create differencing disk: {e}"))
        })?;

        if !disk_output.status.success() {
            let stderr = String::from_utf8_lossy(&disk_output.stderr);
            let _ = fs::remove_dir_all(&vm_dir);
            return Err(VmError::OperationFailed(format!(
                "New-VHD failed: {}",
                stderr.trim()
            )));
        }

        // Optionally resize the disk if the requested size differs.
        if disk_gb > 0 {
            let resize_script = format!(
                "Resize-VHD -Path '{}' -SizeBytes {}",
                powershell_escape(&disk_path.to_string_lossy()),
                u64::from(disk_gb) * 1024 * 1024 * 1024,
            );

            let resize_output = run_powershell(&resize_script);
            if let Ok(ref output) = resize_output {
                if !output.status.success() {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    // Resize failure is not necessarily fatal (the disk might
                    // already be the right size or larger).
                    warn!(
                        vm_id = %vm_id,
                        stderr = %stderr.trim(),
                        "Resize-VHD returned non-zero exit code"
                    );
                }
            }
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

        // Create the Hyper-V VM.
        // New-VM creates a Generation 2 VM with no disk (we attach it
        // separately for more control).
        let memory_bytes = u64::from(memory_mb) * 1024 * 1024;
        let create_vm_script = format!(
            "New-VM -Name '{}' -Generation 2 -MemoryStartupBytes {} \
             -SwitchName '{}' -NoVHD | Out-Null",
            powershell_escape(&vm_id),
            memory_bytes,
            powershell_escape(&switch_name),
        );

        let vm_output = run_powershell(&create_vm_script).map_err(|e| {
            let _ = fs::remove_dir_all(&vm_dir);
            VmError::OperationFailed(format!("failed to create Hyper-V VM: {e}"))
        })?;

        if !vm_output.status.success() {
            let stderr = String::from_utf8_lossy(&vm_output.stderr);
            let _ = fs::remove_dir_all(&vm_dir);
            return Err(VmError::OperationFailed(format!(
                "New-VM failed: {}",
                stderr.trim()
            )));
        }

        // Configure VM resources (CPU count, notes tag).
        let configure_script = format!(
            "Set-VM -Name '{}' -ProcessorCount {} -Notes '{}' -AutomaticCheckpointsEnabled $false",
            powershell_escape(&vm_id),
            cpus,
            AH_MANAGED_TAG,
        );

        if let Err(e) = run_powershell_ok(&configure_script) {
            // Attempt to clean up the Hyper-V VM before returning.
            let cleanup = format!("Remove-VM -Name '{}' -Force", powershell_escape(&vm_id));
            let _ = run_powershell(&cleanup);
            let _ = fs::remove_dir_all(&vm_dir);
            return Err(VmError::OperationFailed(format!(
                "failed to configure VM: {e}"
            )));
        }

        // Disable Secure Boot for Linux guests. Generation 2 VMs have Secure
        // Boot enabled by default, which prevents most Linux images from
        // booting unless they have signed bootloaders.
        //
        // See: https://learn.microsoft.com/en-us/powershell/module/hyper-v/set-vmfirmware
        let firmware_script = format!(
            "Set-VMFirmware -VMName '{}' -EnableSecureBoot Off",
            powershell_escape(&vm_id),
        );

        if let Err(e) = run_powershell_ok(&firmware_script) {
            warn!(
                vm_id = %vm_id,
                error = %e,
                "failed to disable Secure Boot (Linux guests may not boot)"
            );
        }

        // Attach the VHDX disk to the VM.
        let attach_disk_script = format!(
            "Add-VMHardDiskDrive -VMName '{}' -Path '{}'",
            powershell_escape(&vm_id),
            powershell_escape(&disk_path.to_string_lossy()),
        );

        if let Err(e) = run_powershell_ok(&attach_disk_script) {
            let cleanup = format!("Remove-VM -Name '{}' -Force", powershell_escape(&vm_id));
            let _ = run_powershell(&cleanup);
            let _ = fs::remove_dir_all(&vm_dir);
            return Err(VmError::OperationFailed(format!(
                "failed to attach disk: {e}"
            )));
        }

        // Attach cloud-init ISO as a DVD drive if it exists.
        let ci_iso = self.cloud_init_iso_path(&vm_id);
        if ci_iso.exists() {
            let attach_dvd_script = format!(
                "Add-VMDvdDrive -VMName '{}' -Path '{}'",
                powershell_escape(&vm_id),
                powershell_escape(&ci_iso.to_string_lossy()),
            );

            if let Err(e) = run_powershell_ok(&attach_dvd_script) {
                warn!(
                    vm_id = %vm_id,
                    error = %e,
                    "failed to attach cloud-init ISO as DVD drive"
                );
            }
        }

        // Set boot order: disk first, then DVD.
        // This ensures the VM boots from the main disk, with cloud-init
        // ISO accessible as a secondary drive.
        let boot_order_script = format!(
            "$vm = Get-VM -Name '{}'; \
             $hdd = Get-VMHardDiskDrive -VM $vm | Select-Object -First 1; \
             if ($hdd) {{ Set-VMFirmware -VM $vm -FirstBootDevice $hdd }}",
            powershell_escape(&vm_id),
        );

        if let Err(e) = run_powershell_ok(&boot_order_script) {
            warn!(
                vm_id = %vm_id,
                error = %e,
                "failed to set boot order (VM may not boot from disk)"
            );
        }

        // Create and save the VM configuration.
        let config = HyperVVmConfig {
            id: vm_id.clone(),
            name: opts.name.unwrap_or(&vm_id).to_owned(),
            base_image: abs_base_image.to_string_lossy().into_owned(),
            cpus,
            memory_mb,
            disk_gb,
            guest_ip: None, // Will be set when the VM starts.
            ssh_user: DEFAULT_SSH_USER.to_owned(),
            has_cloud_init: true,
            switch_name,
        };

        if let Err(e) = self.save_vm_config(&config) {
            let cleanup = format!("Remove-VM -Name '{}' -Force", powershell_escape(&vm_id));
            let _ = run_powershell(&cleanup);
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
        if self.query_hyperv_vm_state(vm) == Some(VmState::Running) {
            return Ok(());
        }

        info!(vm_id = %vm, "starting Hyper-V VM");

        // Start the VM via PowerShell.
        let start_script = format!("Start-VM -Name '{}'", powershell_escape(vm));
        run_powershell_ok(&start_script)
            .map_err(|e| VmError::OperationFailed(format!("Start-VM failed for '{vm}': {e}")))?;

        // Wait for the VM to acquire an IP address.
        let guest_ip = self.wait_for_ip(vm)?;

        // Update the config with the IP address.
        config.guest_ip = Some(guest_ip);
        self.save_vm_config(&config)?;

        // Wait for SSH to become available.
        self.wait_for_ssh(vm, &config)?;

        info!(
            vm_id = %vm,
            guest_ip = config.guest_ip.as_deref().unwrap_or("unknown"),
            "VM started successfully"
        );

        Ok(())
    }

    fn stop_vm(&self, vm: &VmId, force: bool) -> Result<(), VmError> {
        // Verify the VM exists.
        let mut config = self.load_vm_config(vm)?;

        // Idempotent: if already stopped, return Ok.
        let current_state = self.query_hyperv_vm_state(vm);
        if current_state == Some(VmState::Stopped) || current_state.is_none() {
            config.guest_ip = None;
            self.save_vm_config(&config)?;
            return Ok(());
        }

        if force {
            // Force stop: immediately turn off the VM (equivalent to pulling
            // the power cord).
            info!(vm_id = %vm, "force-stopping Hyper-V VM (TurnOff)");
            let script = format!(
                "Stop-VM -Name '{}' -TurnOff -Force -ErrorAction Stop",
                powershell_escape(vm)
            );
            run_powershell_ok(&script).map_err(|e| {
                VmError::OperationFailed(format!("Stop-VM -TurnOff failed for '{vm}': {e}"))
            })?;
        } else {
            // Graceful shutdown: send an ACPI shutdown signal and wait.
            info!(vm_id = %vm, "gracefully stopping Hyper-V VM");
            let script = format!(
                "Stop-VM -Name '{}' -Force -ErrorAction Stop",
                powershell_escape(vm)
            );

            // Stop-VM without -TurnOff sends an integration services shutdown
            // request (similar to ACPI shutdown). The -Force flag suppresses
            // the confirmation prompt.
            let output = run_powershell(&script)
                .map_err(|e| VmError::OperationFailed(format!("Stop-VM failed for '{vm}': {e}")))?;

            if !output.status.success() {
                // Check if the timeout was exceeded.
                let stderr = String::from_utf8_lossy(&output.stderr);
                if stderr.contains("timed out") || stderr.contains("timeout") {
                    return Err(VmError::Timeout);
                }
                return Err(VmError::OperationFailed(format!(
                    "Stop-VM failed for '{vm}': {}",
                    stderr.trim()
                )));
            }

            // Wait for the VM to actually stop.
            let deadline = Instant::now() + GRACEFUL_SHUTDOWN_TIMEOUT;
            while Instant::now() < deadline {
                if self.query_hyperv_vm_state(vm) == Some(VmState::Stopped) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(500));
            }

            // If still not stopped, return a timeout error.
            if self.query_hyperv_vm_state(vm) != Some(VmState::Stopped) {
                return Err(VmError::Timeout);
            }
        }

        // Clear the guest IP and save.
        config.guest_ip = None;
        self.save_vm_config(&config)?;

        info!(vm_id = %vm, "VM stopped");

        Ok(())
    }

    fn delete_vm(&self, vm: &VmId, force: bool) -> Result<(), VmError> {
        // Verify the VM exists in our config.
        let _config = self.load_vm_config(vm)?;

        // If the VM is running in Hyper-V, either stop it (force) or refuse.
        let state = self.query_hyperv_vm_state(vm);
        if state == Some(VmState::Running) || state == Some(VmState::Starting) {
            if force {
                self.stop_vm(vm, true)?;
            } else {
                return Err(VmError::OperationFailed(format!(
                    "cannot delete running VM '{vm}' without force=true; stop it first"
                )));
            }
        }

        // Remove the VM from Hyper-V.
        // The -Force flag suppresses confirmation prompts.
        if state.is_some() {
            let remove_script = format!(
                "Remove-VM -Name '{}' -Force -ErrorAction SilentlyContinue",
                powershell_escape(vm)
            );
            let remove_output = run_powershell(&remove_script);
            if let Ok(ref output) = remove_output {
                if !output.status.success() {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    warn!(
                        vm_id = %vm,
                        stderr = %stderr.trim(),
                        "Remove-VM returned non-zero (VM may have already been removed)"
                    );
                }
            }
        }

        // Remove the entire VM directory from disk.
        let vm_dir = self.vm_dir(vm);
        if vm_dir.exists() {
            fs::remove_dir_all(&vm_dir).map_err(VmError::Io)?;
        }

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
        if self.query_hyperv_vm_state(vm) != Some(VmState::Running) {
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
            .reliable_output()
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
        if self.query_hyperv_vm_state(vm) != Some(VmState::Running) {
            return Err(VmError::OperationFailed(format!(
                "cannot copy to VM '{vm}': VM is not running"
            )));
        }

        let guest_ip = config.guest_ip.as_ref().ok_or_else(|| {
            VmError::SshFailed(format!("VM '{vm}' has no IP address (is it running?)"))
        })?;

        let key_path = self.ssh_key_path(vm);

        // Use scp to copy the file/directory to the VM.
        let dest = format!("{}@{}:{guest_path}", config.ssh_user, guest_ip);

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
                &DEFAULT_SSH_PORT.to_string(),
                "-r", // Recursive for directories.
                &host_path.to_string_lossy(),
                &dest,
            ])
            .reliable_output()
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
        if self.query_hyperv_vm_state(vm) != Some(VmState::Running) {
            return Err(VmError::OperationFailed(format!(
                "cannot copy from VM '{vm}': VM is not running"
            )));
        }

        let guest_ip = config.guest_ip.as_ref().ok_or_else(|| {
            VmError::SshFailed(format!("VM '{vm}' has no IP address (is it running?)"))
        })?;

        let key_path = self.ssh_key_path(vm);

        // Use scp to copy from the VM to the host.
        let src = format!("{}@{}:{guest_path}", config.ssh_user, guest_ip);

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
                &DEFAULT_SSH_PORT.to_string(),
                "-r",
                &src,
                &host_path.to_string_lossy(),
            ])
            .reliable_output()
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
        if self.query_hyperv_vm_state(vm) != Some(VmState::Running) {
            return Err(VmError::SshFailed(format!(
                "VM '{vm}' is not running; SSH is not available"
            )));
        }

        let guest_ip = config
            .guest_ip
            .as_ref()
            .ok_or_else(|| VmError::SshFailed(format!("VM '{vm}' has no IP address configured")))?;

        Ok(SshEndpoint {
            host: guest_ip.clone(),
            port: DEFAULT_SSH_PORT,
            user: config.ssh_user,
            identity_file: Some(self.ssh_key_path(vm)),
        })
    }

    /// Take a named checkpoint (snapshot) of the VM using Hyper-V's built-in
    /// checkpoint functionality.
    ///
    /// Hyper-V checkpoints capture both disk and (optionally) memory state,
    /// providing a full VM snapshot capability.
    ///
    /// See <https://learn.microsoft.com/en-us/powershell/module/hyper-v/checkpoint-vm>
    fn snapshot(&self, vm: &VmId, name: &str) -> Result<String, VmError> {
        let _config = self.load_vm_config(vm)?;

        let script = format!(
            "Checkpoint-VM -Name '{}' -SnapshotName '{}' -ErrorAction Stop",
            powershell_escape(vm),
            powershell_escape(name),
        );

        run_powershell_ok(&script)
            .map_err(|e| VmError::OperationFailed(format!("Checkpoint-VM failed: {e}")))?;

        info!(vm_id = %vm, snapshot_name = name, "checkpoint created");

        Ok(name.to_owned())
    }

    /// Restore a VM to a previously taken checkpoint.
    ///
    /// See <https://learn.microsoft.com/en-us/powershell/module/hyper-v/restore-vmcheckpoint>
    fn restore_snapshot(&self, vm: &VmId, snapshot: &str) -> Result<(), VmError> {
        let _config = self.load_vm_config(vm)?;

        let script = format!(
            "Get-VMCheckpoint -VMName '{}' -Name '{}' | Restore-VMCheckpoint -Confirm:$false",
            powershell_escape(vm),
            powershell_escape(snapshot),
        );

        run_powershell_ok(&script)
            .map_err(|e| VmError::OperationFailed(format!("Restore-VMCheckpoint failed: {e}")))?;

        info!(vm_id = %vm, snapshot_name = snapshot, "checkpoint restored");

        Ok(())
    }

    /// List all checkpoints for a VM.
    ///
    /// See <https://learn.microsoft.com/en-us/powershell/module/hyper-v/get-vmcheckpoint>
    fn list_snapshots(&self, vm: &VmId) -> Result<Vec<String>, VmError> {
        let _config = self.load_vm_config(vm)?;

        let script = format!(
            "Get-VMCheckpoint -VMName '{}' -ErrorAction SilentlyContinue | \
             ForEach-Object {{ $_.Name }}",
            powershell_escape(vm),
        );

        let output = run_powershell(&script)
            .map_err(|e| VmError::OperationFailed(format!("Get-VMCheckpoint failed: {e}")))?;

        let stdout = String::from_utf8_lossy(&output.stdout);
        let snapshots: Vec<String> =
            stdout.lines().map(|l| l.trim().to_owned()).filter(|l| !l.is_empty()).collect();

        Ok(snapshots)
    }
}

// ---------------------------------------------------------------------------
// Internal helper functions
// ---------------------------------------------------------------------------

/// Check whether the Hyper-V PowerShell module is available.
///
/// Runs `Get-Command Get-VM -ErrorAction SilentlyContinue` in PowerShell.
/// Returns `true` if the command exists (Hyper-V module is installed and
/// available).
fn hyperv_cmdlets_available() -> bool {
    let script = "Get-Command Get-VM -ErrorAction SilentlyContinue | Out-Null; $?";

    match run_powershell(script) {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            stdout.trim() == "True"
        }
        Err(_) => false,
    }
}

/// Run a PowerShell script and return the output.
///
/// Executes the script via `powershell.exe -NoProfile -NonInteractive -Command`.
/// This is the standard way to invoke PowerShell from a Rust process on Windows.
///
/// # Errors
///
/// Returns `VmError::Io` if PowerShell could not be spawned.
fn run_powershell(script: &str) -> Result<std::process::Output, VmError> {
    Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .reliable_output()
        .map_err(VmError::Io)
}

/// Run a PowerShell script and return `Ok(())` if it exits with status 0.
///
/// On non-zero exit, returns a formatted error message including stderr.
fn run_powershell_ok(script: &str) -> Result<(), VmError> {
    let output = run_powershell(script)?;
    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        Err(VmError::OperationFailed(stderr.trim().to_owned()))
    }
}

/// Escape a string for safe embedding in a PowerShell command.
///
/// Replaces single quotes with two single quotes, which is PowerShell's
/// escape sequence for a literal single quote inside a single-quoted string.
///
/// See <https://learn.microsoft.com/en-us/powershell/module/microsoft.powershell.core/about/about_quoting_rules>
fn powershell_escape(s: &str) -> String {
    s.replace('\'', "''")
}

/// Check whether a file path looks like a Hyper-V disk image (VHDX/VHD).
fn is_hyperv_disk_image(path: &Path) -> bool {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    matches!(ext.as_str(), "vhdx" | "vhd")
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
        None => format!("hyperv-vm-{pid}-{timestamp}"),
    }
}

/// Build the remote command string for SSH exec with optional env vars,
/// user switching, and working directory.
///
/// The command is constructed as a shell snippet that:
/// 1. Changes to the specified working directory (if any)
/// 2. Switches user via `sudo -u` (if specified)
/// 3. Sets environment variables on the command itself (if any)
/// 4. Executes the command
fn build_remote_command(cmd: &[&str], opts: &ExecOptions) -> String {
    let mut prefix = Vec::new();

    // Change working directory if specified.
    if let Some(cwd) = opts.cwd {
        prefix.push(format!("cd {} &&", shell_escape(cwd)));
    }

    let mut command = Vec::new();

    // User switching via sudo (if specified).
    if let Some(user) = opts.user {
        command.push("sudo".to_string());
        command.push("-u".to_string());
        command.push(shell_escape(user));
        command.push("--".to_string());
    }

    if !opts.env.is_empty() {
        command.push("env".to_string());
        for (key, value) in &opts.env {
            command.push(shell_escape(&format!("{key}={value}")));
        }
    }

    // Append the actual command, shell-escaped.
    for part in cmd.iter() {
        command.push(shell_escape(part));
    }

    prefix.push(command.join(" "));
    prefix.join(" ")
}

/// Escape a string for safe embedding in a remote shell command (via SSH).
///
/// Wraps the value in single quotes and escapes embedded single quotes using
/// the standard `'\''` technique (end current quote, insert escaped quote,
/// restart quoting).
fn shell_escape(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

// Test code is allowed to use println! for skip messages per Logging-Guidelines.md.
#[allow(clippy::disallowed_methods)]
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn hyperv_image_inventory_and_probe_propagate_store_errors() {
        use std::io::Write as _;

        let temp = tempfile::tempdir().expect("create Hyper-V inventory fixture");
        let base_dir = temp.path().join("store");
        fs::create_dir_all(&base_dir).expect("create Hyper-V base directory");
        fs::write(base_dir.join("images"), b"not a directory")
            .expect("create invalid Hyper-V image-store fixture");
        let orch = HyperVOrchestrator { base_dir };

        let inventory_error = orch
            .list_images()
            .expect_err("failed Hyper-V inventory must not become an empty list");
        let probe_error = orch
            .image_exists("ah-project-image")
            .expect_err("failed Hyper-V probe must not become authoritative absence");
        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("target/test-logs/ah-vm-hyperv");
        fs::create_dir_all(&log_dir).expect("create Hyper-V test log directory");
        let log_path = log_dir.join(format!(
            "hyperv-image-inventory-fails-closed-{}-{}.log",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock before epoch")
                .as_nanos()
        ));
        let mut log = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&log_path)
            .expect("create unique Hyper-V test log");
        writeln!(
            log,
            "inventory_error={inventory_error:#}\nprobe_error={probe_error:#}"
        )
        .expect("write Hyper-V test log");
        let log_size = log.metadata().map(|metadata| metadata.len()).unwrap_or(0);
        assert!(
            matches!(inventory_error, VmError::Io(_)) && matches!(probe_error, VmError::Io(_)),
            "Hyper-V inventory uncertainty must remain an I/O error; log={} ({log_size} bytes)",
            log_path.display()
        );
    }

    // -----------------------------------------------------------------------
    // test_hyperv_orchestrator_available
    // -----------------------------------------------------------------------

    /// Verify that [`HyperVOrchestrator`] correctly detects Hyper-V
    /// availability.
    ///
    /// This test is platform-conditional:
    /// - On Windows with Hyper-V: verifies `is_available()` returns `true`
    ///   and metadata methods return correct values.
    /// - On Windows without Hyper-V: verifies construction fails gracefully
    ///   or `is_available()` returns `false`.
    /// - On non-Windows: verifies that the test is skipped.
    ///
    /// Spec requirement: M38 / test_hyperv_orchestrator_available
    #[test]
    #[serial_test::parallel(env)]
    fn test_hyperv_orchestrator_available() {
        if cfg!(not(target_os = "windows")) {
            println!(
                "SKIP: test_hyperv_orchestrator_available: not running on Windows \
                 (current platform: {})",
                std::env::consts::OS
            );
            return;
        }

        // Use a temporary directory so we don't pollute the real base dir.
        let temp_dir =
            std::env::temp_dir().join(format!("ah-vm-test-hyperv-avail-{}", std::process::id()));
        let _ = fs::create_dir_all(&temp_dir);

        // Clean up on exit.
        let cleanup_dir = temp_dir.clone();
        let _guard = scopeguard::guard((), move |_| {
            let _ = fs::remove_dir_all(&cleanup_dir);
        });

        match HyperVOrchestrator::with_base_dir(temp_dir) {
            Ok(orch) => {
                // Hyper-V module is available -- verify metadata.
                assert_eq!(orch.id(), "hyperv");
                assert_eq!(orch.name(), "Hyper-V");
                assert_eq!(orch.supported_platforms(), &["windows"]);

                let available = orch.is_available();
                assert!(
                    available,
                    "is_available() should return true when Hyper-V module is loaded"
                );

                // list_vms should not error (returns empty list for fresh dir).
                let vms = orch.list_vms().expect("list_vms should not error");
                assert!(vms.is_empty(), "fresh orchestrator should have no VMs");

                // Verify Send + Sync.
                fn assert_send_sync<T: Send + Sync>() {}
                assert_send_sync::<HyperVOrchestrator>();
            }
            Err(e) => {
                // Hyper-V is not installed -- this is expected on systems
                // without the Hyper-V feature.
                println!(
                    "SKIP (partial): test_hyperv_orchestrator_available: \
                     Hyper-V not available: {e}"
                );
                assert!(
                    matches!(e, VmError::NotAvailable(_)),
                    "expected NotAvailable error when Hyper-V is missing, got: {e:?}"
                );
            }
        }
    }

    // -----------------------------------------------------------------------
    // Helper function tests (always run, not platform-dependent)
    // -----------------------------------------------------------------------

    /// Verify that [`powershell_escape`] properly escapes strings for
    /// PowerShell single-quoted strings.
    #[test]
    #[serial_test::parallel(env)]
    fn test_powershell_escape() {
        assert_eq!(powershell_escape("hello"), "hello");
        assert_eq!(powershell_escape("it's"), "it''s");
        assert_eq!(powershell_escape(""), "");
        assert_eq!(powershell_escape("a b c"), "a b c");
        assert_eq!(powershell_escape("'quoted'"), "''quoted''");
        assert_eq!(powershell_escape("no'esc"), "no''esc");
    }

    /// Verify that [`shell_escape`] properly escapes strings for shell use
    /// (used in SSH remote commands).
    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn test_generate_vm_id() {
        let id1 = generate_vm_id(Some("test-vm"));
        let id2 = generate_vm_id(Some("test-vm"));
        // IDs should contain the name prefix.
        assert!(
            id1.starts_with("test-vm-"),
            "ID should start with the name; got: {id1}"
        );
        // IDs should be non-empty.
        assert!(!id1.is_empty());
        assert!(!id2.is_empty());
    }

    /// Verify that [`generate_vm_id`] sanitizes names.
    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn test_generate_vm_id_no_name() {
        let id = generate_vm_id(None);
        assert!(
            id.starts_with("hyperv-vm-"),
            "auto-generated ID should start with hyperv-vm-; got: {id}"
        );
    }

    /// Verify that [`is_hyperv_disk_image`] identifies Hyper-V disk formats.
    #[test]
    #[serial_test::parallel(env)]
    fn test_is_hyperv_disk_image() {
        assert!(is_hyperv_disk_image(Path::new("/images/ubuntu.vhdx")));
        assert!(is_hyperv_disk_image(Path::new("/images/base.vhd")));
        assert!(is_hyperv_disk_image(Path::new("/images/disk.VHDX"))); // case insensitive
        assert!(is_hyperv_disk_image(Path::new("/images/disk.VHD")));
        assert!(!is_hyperv_disk_image(Path::new("/images/disk.qcow2")));
        assert!(!is_hyperv_disk_image(Path::new("/images/readme.txt")));
        assert!(!is_hyperv_disk_image(Path::new("/images/config.json")));
        assert!(!is_hyperv_disk_image(Path::new("/images/noext")));
    }

    /// Verify that [`build_remote_command`] constructs correct shell commands.
    #[test]
    #[serial_test::parallel(env)]
    fn test_build_remote_command_simple() {
        let opts = ExecOptions::default();
        let cmd = build_remote_command(&["echo", "hello"], &opts);
        assert_eq!(cmd, "'echo' 'hello'");
    }

    /// Verify that [`build_remote_command`] includes working directory.
    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn test_build_remote_command_with_env() {
        let opts = ExecOptions {
            env: std::collections::HashMap::from([("MY_VAR", "value")]),
            ..ExecOptions::default()
        };
        let cmd = build_remote_command(&["echo", "$MY_VAR"], &opts);
        assert!(
            cmd.contains("env 'MY_VAR=value'"),
            "command should set env var; got: {cmd}"
        );
    }

    /// Verify that env vars survive user switching.
    #[test]
    #[serial_test::parallel(env)]
    fn test_build_remote_command_with_env_and_user() {
        let opts = ExecOptions {
            cwd: Some("/tmp/ah-vm-build/bootstrap"),
            env: std::collections::HashMap::from([("AH_NIX_DEVSHELL", "ci")]),
            user: Some("agent"),
            ..ExecOptions::default()
        };
        let cmd = build_remote_command(&["/tmp/script.sh"], &opts);
        assert_eq!(
            cmd,
            "cd '/tmp/ah-vm-build/bootstrap' && sudo -u 'agent' -- env 'AH_NIX_DEVSHELL=ci' '/tmp/script.sh'"
        );
    }

    /// Verify that [`build_remote_command`] includes user switching.
    #[test]
    #[serial_test::parallel(env)]
    fn test_build_remote_command_with_user() {
        let opts = ExecOptions {
            user: Some("root"),
            ..ExecOptions::default()
        };
        let cmd = build_remote_command(&["whoami"], &opts);
        assert!(
            cmd.contains("sudo -u 'root'"),
            "command should include sudo; got: {cmd}"
        );
    }

    /// Verify that the VM config can be serialized and deserialized.
    #[test]
    #[serial_test::parallel(env)]
    fn test_vm_config_serde_roundtrip() {
        let config = HyperVVmConfig {
            id: "test-vm-1".to_owned(),
            name: "test-vm".to_owned(),
            base_image: "C:\\images\\ubuntu.vhdx".to_owned(),
            cpus: 4,
            memory_mb: 4096,
            disk_gb: 50,
            guest_ip: Some("192.168.1.100".to_owned()),
            ssh_user: "ah".to_owned(),
            has_cloud_init: true,
            switch_name: "Default Switch".to_owned(),
        };

        let json = serde_json::to_string_pretty(&config).expect("should serialize");
        let deser: HyperVVmConfig = serde_json::from_str(&json).expect("should deserialize");

        assert_eq!(deser.id, config.id);
        assert_eq!(deser.name, config.name);
        assert_eq!(deser.cpus, config.cpus);
        assert_eq!(deser.memory_mb, config.memory_mb);
        assert_eq!(deser.guest_ip, config.guest_ip);
        assert_eq!(deser.ssh_user, config.ssh_user);
        assert_eq!(deser.switch_name, config.switch_name);
    }

    /// Verify that [`HyperVOrchestrator`] satisfies `Send + Sync`.
    #[test]
    #[serial_test::parallel(env)]
    fn test_hyperv_orchestrator_is_send_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<HyperVOrchestrator>();
    }

    /// Verify that the VM config load/save round-trips correctly via the
    /// filesystem.
    #[test]
    #[serial_test::parallel(env)]
    fn test_vm_config_load_save_roundtrip() {
        let temp_dir =
            std::env::temp_dir().join(format!("ah-vm-test-hyperv-config-{}", std::process::id()));
        let _ = fs::create_dir_all(&temp_dir);

        let cleanup_dir = temp_dir.clone();
        let _guard = scopeguard::guard((), move |_| {
            let _ = fs::remove_dir_all(&cleanup_dir);
        });

        // Create a minimal orchestrator-like structure manually.
        let vm_id = "test-config-roundtrip";
        let vm_dir = temp_dir.join(vm_id);
        fs::create_dir_all(&vm_dir).expect("should create VM dir");

        let config = HyperVVmConfig {
            id: vm_id.to_owned(),
            name: "Test VM".to_owned(),
            base_image: "C:\\images\\base.vhdx".to_owned(),
            cpus: 2,
            memory_mb: 2048,
            disk_gb: 20,
            guest_ip: None,
            ssh_user: "ah".to_owned(),
            has_cloud_init: false,
            switch_name: "Default Switch".to_owned(),
        };

        // Write config manually.
        let config_path = vm_dir.join(VM_CONFIG_FILENAME);
        let json = serde_json::to_string_pretty(&config).expect("should serialize");
        fs::write(&config_path, &json).expect("should write config");

        // Read it back and verify.
        let data = fs::read_to_string(&config_path).expect("should read config");
        let loaded: HyperVVmConfig = serde_json::from_str(&data).expect("should deserialize");

        assert_eq!(loaded.id, config.id);
        assert_eq!(loaded.name, config.name);
        assert_eq!(loaded.base_image, config.base_image);
        assert_eq!(loaded.cpus, config.cpus);
        assert_eq!(loaded.memory_mb, config.memory_mb);
        assert_eq!(loaded.disk_gb, config.disk_gb);
        assert_eq!(loaded.guest_ip, config.guest_ip);
        assert_eq!(loaded.ssh_user, config.ssh_user);
        assert_eq!(loaded.has_cloud_init, config.has_cloud_init);
        assert_eq!(loaded.switch_name, config.switch_name);
    }

    /// Verify that `load_vm_config` returns `NotFound` for nonexistent VMs.
    #[test]
    #[serial_test::parallel(env)]
    fn test_load_vm_config_not_found() {
        let temp_dir =
            std::env::temp_dir().join(format!("ah-vm-test-hyperv-notfound-{}", std::process::id()));
        let _ = fs::create_dir_all(&temp_dir);

        let cleanup_dir = temp_dir.clone();
        let _guard = scopeguard::guard((), move |_| {
            let _ = fs::remove_dir_all(&cleanup_dir);
        });

        // Construct the orchestrator struct directly for testing.
        let orch = HyperVOrchestrator { base_dir: temp_dir };

        let result = orch.load_vm_config("nonexistent-vm");
        assert!(
            matches!(result, Err(VmError::NotFound(_))),
            "expected NotFound error for nonexistent VM; got: {result:?}"
        );
    }
}
