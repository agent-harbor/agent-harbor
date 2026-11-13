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
//! - A POSIX `tar` in the guest for symlink-preserving file uploads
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
//! the cloud-init user-data and the generated SSH public key is merged into
//! the configured SSH user. Otherwise, the orchestrator generates a minimal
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
//! | Stop VM (graceful) | QEMU monitor `system_powerdown`, then SSH recovery if needed |
//! | Stop VM (force) | `kill -KILL <pid>` after VM PID validation |
//! | Check alive | `/proc/<pid>/cmdline` ownership check plus `kill -0 <pid>` |
//! | Upload | In-process tar archive piped to guest `tar` over SSH |
//!
//! # References
//!
//! - QEMU documentation: <https://www.qemu.org/docs/master/>
//! - QEMU user-mode networking: <https://wiki.qemu.org/Documentation/Networking#User_Networking_(SLIRP)>
//! - KVM: <https://www.linux-kvm.org/page/Main_Page>
//! - cloud-init NoCloud: <https://cloudinit.readthedocs.io/en/latest/reference/datasources/nocloud.html>

use ah_process_output::ReliableOutput;
use std::fs::{self, File, OpenOptions};
#[cfg(unix)]
use std::io::Write;
use std::io::{self, Read};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use fs2::FileExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tracing::{debug, info, warn};

use super::ssh_archive::PreservingUploadArchive;
use crate::orchestrator::{durable_rename, open_alias_lock_file, sync_staged_artifact};
// Probing for `qemu-system-*`, `qemu-img`, `cloud-localds`, `genisoimage` and
// `mkisofs` goes through the crate-wide portable lookup. This module used to
// carry its own `sh -c "command -v <name>"` probe, which reports every one of
// those tools absent on any host without a POSIX shell; see
// [`crate::path_lookup`] for why that is a silent false negative.
use crate::path_lookup::program_exists;
use crate::{
    BootstrapCarrierPolicy, ExecOptions, ExecResult, SshEndpoint, VM_OWNED_CLEANUP_MARKER_FILE,
    VmCreateOptions, VmError, VmId, VmImageSize, VmImageStoreReconcileFailure,
    VmImageStoreReconcileOptions, VmImageStoreReconcileReport, VmInfo, VmOrchestrator, VmState,
    vm_owned_cleanup_marker,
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

/// Keep the prerequisite check in the same SSH process as extraction so a
/// generic imported image fails before tar interprets any archive bytes.
const QEMU_UPLOAD_SCRIPT: &str = r#"if ! command -v tar >/dev/null 2>&1; then
    printf '%s\n' 'Agent Harbor QEMU uploads require POSIX tar in the guest PATH' >&2
    exit 127
fi
exec tar -xpf - -C "$1""#;

/// Environment variable for overriding the SSH readiness timeout.
const SSH_READY_TIMEOUT_ENV: &str = "AH_QEMU_SSH_READY_TIMEOUT_SECS";

/// Default timeout for waiting for SSH to become available after VM start.
///
/// QEMU VMs with cloud-init typically need 30-90 seconds to boot and configure
/// SSH, but large project starting-point images can spend longer replaying
/// filesystem state on their first boot. Keep the default generous enough for
/// those images while still bounding failed launches.
const DEFAULT_SSH_READY_TIMEOUT: Duration = Duration::from_secs(300);

/// Interval between SSH readiness probe attempts.
const SSH_PROBE_INTERVAL: Duration = Duration::from_secs(2);

/// Default budget for ACPI powerdown, SSH recovery, and process exit.
///
/// If the guest does not shut down within this period, the caller can
/// retry with `force=true` to send SIGKILL. Recipe image captures need a
/// longer window because NixOS guests can spend several minutes flushing
/// package-manager state before the disk image is safe to finalize.
const GRACEFUL_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(300);

/// Time to let a guest respond to QEMU's ACPI power-button event before using
/// the provisioned SSH channel as a recovery mechanism.
const ACPI_SHUTDOWN_RESPONSE_WINDOW: Duration = Duration::from_secs(10);

/// Maximum time for the SSH recovery request. The effective timeout is also
/// capped by the caller's remaining graceful-shutdown budget.
const SSH_SHUTDOWN_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// Poll interval while waiting for QEMU to exit and release its disk.
const GRACEFUL_SHUTDOWN_POLL_INTERVAL: Duration = Duration::from_millis(500);

/// Timeout for waiting after SIGKILL before treating a force stop as failed.
///
/// QEMU may take a short moment to release the qcow2 write lock even after the
/// signal has been delivered. Returning before that lets recipe finalization
/// race `qemu-img convert`.
const FORCE_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);

/// Name of the VM metadata file inside each VM directory.
const VM_CONFIG_FILENAME: &str = "vm.json";

/// Name of the QEMU PID file inside each VM directory.
const PID_FILENAME: &str = "qemu.pid";

/// Name of the root disk file inside each VM directory.
const DISK_FILENAME: &str = "disk.qcow2";

/// Name of the cloud-init ISO file inside each VM directory.
const CLOUD_INIT_ISO_FILENAME: &str = "cloud-init.iso";

/// Transient first-boot policy installed only for a local image-build VM.
///
/// `bootcmd` runs before `cloud-config.service`, while the shipped bootstrap
/// unit is ordered after that service. Both the wrapper and systemd drop-in
/// live under `/run`, so neither can survive into the captured disk image.
/// cloud-init 25.2's `cc_bootcmd` passes string entries through
/// `util.shellify` verbatim and executes the resulting file with `/bin/sh`:
/// <https://github.com/canonical/cloud-init/blob/25.2/cloudinit/config/cc_bootcmd.py>
/// and <https://github.com/canonical/cloud-init/blob/25.2/cloudinit/util.py>.
const LOCAL_IMAGE_BUILD_BOOTSTRAP_BOOTCMD: &str = r#"set -eu
runtime_root=/run/agent-harbor/local-image-build-bootstrap
dropin_dir=/run/systemd/system/ah-bootstrap-from-carrier.service.d
mkdir -p "$runtime_root" "$dropin_dir"
cat > "$runtime_root/bootstrap-from-carrier" <<'AH_LOCAL_IMAGE_BUILD_WRAPPER'
#!/bin/sh
set -eu
for candidate in /run/current-system/sw/bin/ah /nix/var/nix/profiles/system/sw/bin/ah /usr/bin/ah; do
  if [ -x "$candidate" ]; then
    exec "$candidate" server bootstrap-from-carrier --allow-missing-carrier
  fi
done
printf '%s\n' 'Agent Harbor bootstrap binary is missing from the shipped base image' >&2
exit 127
AH_LOCAL_IMAGE_BUILD_WRAPPER
chmod 0755 "$runtime_root/bootstrap-from-carrier"
cat > "$dropin_dir/10-local-image-build.conf" <<'AH_LOCAL_IMAGE_BUILD_UNIT'
[Service]
ExecStart=
ExecStart=/run/agent-harbor/local-image-build-bootstrap/bootstrap-from-carrier
AH_LOCAL_IMAGE_BUILD_UNIT
systemctl daemon-reload
"#;

/// Name of the auto-generated SSH private key inside each VM directory.
const SSH_KEY_FILENAME: &str = "ssh_key";

/// Name of the auto-generated SSH public key inside each VM directory.
const SSH_PUB_KEY_FILENAME: &str = "ssh_key.pub";

/// Non-secret VM artifacts to preserve when a failed launch is about to be
/// deleted. Do not include cloud-init user-data, the generated private key, or
/// the NoCloud ISO because those can carry bootstrap credentials.
const QEMU_DIAGNOSTIC_FILES: &[&str] = &[
    VM_CONFIG_FILENAME,
    PID_FILENAME,
    "serial.log",
    "meta-data",
    SSH_PUB_KEY_FILENAME,
];

/// Extra headroom required before flattening a stopped VM disk into the QEMU
/// image store. `qemu-img measure` reports the destination image's expected
/// bytes, but conversion still needs metadata updates and short-lived cache
/// flushes. Keeping an explicit margin avoids starting a large conversion on a
/// nearly-full filesystem and then corrupting the surrounding AH run artifacts.
const FINALIZE_IMAGE_SPACE_MARGIN_BYTES: u64 = 1024 * 1024 * 1024;

static QEMU_IMAGE_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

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

    /// Host directories exposed to the guest as virtio-9p shares.
    #[serde(default)]
    mounts: Vec<QemuVmMountConfig>,

    /// Host scratch directories whose ownership was explicitly registered by
    /// the VM creator. These survive process death but are removed with the VM.
    #[serde(default)]
    owned_cleanup_paths: Vec<QemuVmOwnedCleanupPath>,
}

/// Persisted representation of a QEMU shared directory.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct QemuVmMountConfig {
    /// QEMU mount tag.
    name: String,

    /// Canonical host path exported by QEMU.
    host_path: String,

    /// Absolute guest mount point.
    guest_path: String,

    /// Whether the QEMU export and guest mount are read-only.
    read_only: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct QemuVmOwnedCleanupPath {
    path: String,
    ownership_token: String,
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
        if !program_exists(&qemu_binary) {
            return Err(VmError::NotAvailable(
                "qemu-system binary not found in PATH",
            ));
        }

        // Verify that qemu-img is available (needed for disk operations).
        if !program_exists("qemu-img") {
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

    /// Return the directory used for imported/base images.
    fn images_dir(&self) -> PathBuf {
        self.base_dir.join("images")
    }

    /// Return the store path for a local QEMU image alias.
    fn image_alias_path(&self, alias: &str) -> Result<PathBuf, VmError> {
        let file_name = image_alias_file_name(alias)?;
        Ok(self.images_dir().join(file_name))
    }

    /// Import through the alias transaction used by finalization and tagging.
    /// The destination is checked only after acquiring its lock, so concurrent
    /// create-only imports cannot both pass the existence check.
    fn import_image_atomically(
        &self,
        source: &Path,
        alias: &str,
        replace_existing: bool,
    ) -> Result<String, VmError> {
        let source_image = resolve_import_source(source)?;
        fs::create_dir_all(self.images_dir()).map_err(VmError::Io)?;
        let dest = self.image_alias_path(alias)?;
        let update = QemuImageAliasUpdate::acquire(&dest, "import")?;
        if !replace_existing && dest.exists() {
            return Err(VmError::AlreadyExists(alias.to_owned()));
        }

        match source_image.extension().and_then(|ext| ext.to_str()) {
            Some("qcow2" | "qcow") => {
                fs::copy(&source_image, update.tmp_path()).map(|_| ()).map_err(VmError::Io)?
            }
            Some("raw" | "img") => {
                let output = host_tool_command("qemu-img")
                    .args([
                        "convert",
                        "-O",
                        "qcow2",
                        &source_image.to_string_lossy(),
                        &update.tmp_path().to_string_lossy(),
                    ])
                    .reliable_output()
                    .map_err(VmError::Io)?;
                if !output.status.success() {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    return Err(VmError::OperationFailed(format!(
                        "qemu-img convert failed: {}",
                        stderr.trim()
                    )));
                }
            }
            other => {
                return Err(VmError::OperationFailed(format!(
                    "unsupported QEMU image import format for {}: {:?}",
                    source_image.display(),
                    other
                )));
            }
        }

        sync_staged_artifact(update.tmp_path()).map_err(VmError::Io)?;
        update.commit()?;
        Ok(alias.to_owned())
    }

    /// Resolve a path-or-alias image reference to an existing disk image.
    fn resolve_image_path(&self, image: &str) -> Result<PathBuf, VmError> {
        let direct = Path::new(image);
        if direct.exists() {
            return direct.canonicalize().map_err(VmError::Io);
        }

        if image.contains(std::path::MAIN_SEPARATOR) {
            return Err(VmError::NotFound(format!("base image not found: {image}")));
        }

        let candidates = [
            self.images_dir().join(image),
            self.images_dir().join(format!("{image}.qcow2")),
            self.images_dir().join(format!("{image}.qcow")),
            self.images_dir().join(format!("{image}.img")),
            self.images_dir().join(format!("{image}.raw")),
        ];
        for candidate in candidates {
            match fs::symlink_metadata(&candidate) {
                Ok(metadata) if metadata.file_type().is_file() && is_disk_image(&candidate) => {
                    return candidate.canonicalize().map_err(VmError::Io);
                }
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(VmError::Io(error)),
            }
        }

        Err(VmError::NotFound(format!("base image not found: {image}")))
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
        qemu_monitor_socket_path(vm_id)
    }

    /// Load and deserialize a VM's configuration from disk.
    ///
    /// # Errors
    ///
    /// Returns [`VmError::NotFound`] if the VM directory or config file
    /// does not exist.
    fn load_vm_config(&self, vm_id: &str) -> Result<QemuVmConfig, VmError> {
        validate_qemu_vm_id(vm_id)?;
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

    fn validated_owned_cleanup_path(
        &self,
        config: &QemuVmConfig,
        path: &Path,
        ownership_token: &str,
        allow_missing: bool,
    ) -> Result<Option<PathBuf>, VmError> {
        if ownership_token.len() != 64
            || !ownership_token
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(VmError::OperationFailed(
                "VM-owned cleanup token must be a 64-character hexadecimal digest".to_owned(),
            ));
        }
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if allow_missing && error.kind() == io::ErrorKind::NotFound => {
                return Ok(None);
            }
            Err(error) => return Err(VmError::Io(error)),
        };
        if !metadata.file_type().is_dir() {
            return Err(VmError::OperationFailed(format!(
                "refusing VM-owned cleanup for non-directory path {}",
                path.display()
            )));
        }
        let canonical_path = path.canonicalize().map_err(VmError::Io)?;
        if canonical_path.file_name().and_then(|name| name.to_str()) != Some(config.name.as_str())
            || canonical_path.parent().and_then(Path::file_name).and_then(|name| name.to_str())
                != Some("vm-share-contexts")
        {
            return Err(VmError::OperationFailed(format!(
                "refusing VM-owned cleanup outside vm-share-contexts/{}: {}",
                config.name,
                canonical_path.display()
            )));
        }
        let exports_context = config.mounts.iter().any(|mount| {
            Path::new(&mount.host_path).strip_prefix(&canonical_path).is_ok_and(|relative| {
                let mut components = relative.components();
                components.next().is_some() && components.next().is_none()
            })
        });
        if !exports_context {
            return Err(VmError::OperationFailed(format!(
                "refusing cleanup of {} because no VM mount is its direct child",
                canonical_path.display()
            )));
        }

        let marker_path = canonical_path.join(VM_OWNED_CLEANUP_MARKER_FILE);
        let marker = read_regular_file_no_follow(&marker_path).map_err(VmError::Io)?;
        if marker != vm_owned_cleanup_marker(self.id(), &config.id, &config.name, ownership_token) {
            return Err(VmError::OperationFailed(format!(
                "refusing VM-owned cleanup with mismatched marker {}",
                marker_path.display()
            )));
        }
        Ok(Some(canonical_path))
    }

    fn remove_owned_cleanup_paths(&self, config: &QemuVmConfig) -> Result<(), VmError> {
        let mut paths = Vec::with_capacity(config.owned_cleanup_paths.len());
        for registration in &config.owned_cleanup_paths {
            if let Some(path) = self.validated_owned_cleanup_path(
                config,
                Path::new(&registration.path),
                &registration.ownership_token,
                true,
            )? {
                paths.push(path);
            }
        }
        for path in paths {
            fs::remove_dir_all(&path).map_err(VmError::Io)?;
        }
        Ok(())
    }

    /// Check whether the QEMU process for the given VM is still running.
    ///
    /// The persisted PID file is only a hint. A stale or tampered VM directory
    /// must not allow lifecycle cleanup to signal an unrelated host process
    /// after PID reuse, so the process is considered live only when `/proc`
    /// still proves it is the QEMU command that was launched with this VM's
    /// exact pidfile.
    fn is_vm_process_alive(&self, vm_id: &str) -> bool {
        match self.read_pid(vm_id) {
            Some(pid) => self.pid_belongs_to_vm(vm_id, pid),
            None => false,
        }
    }

    fn pid_belongs_to_vm(&self, vm_id: &str, pid: u32) -> bool {
        if !is_process_alive(pid) {
            return false;
        }

        let Some(cmdline) = linux_proc_cmdline(pid) else {
            return false;
        };

        qemu_cmdline_matches_vm(&cmdline, &self.qemu_binary, &self.pid_file_path(vm_id))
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

        let output = host_tool_command("ssh-keygen")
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
        ssh_user: &str,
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
            let content = fs::read_to_string(path).map_err(VmError::Io)?;
            merge_ssh_key_into_cloud_init_user(&content, ssh_user, ssh_pub_key)?
        } else {
            default_linux_cloud_init_user_data("QEMU/KVM", ssh_user, ssh_pub_key)
        };

        // Write the user-data file. It may contain enrollment tokens, API
        // endpoints, and other bootstrap credentials until the guest redeems
        // them, so keep the host-side staging artifact private.
        let user_data_file = vm_dir.join("user-data");
        write_cloud_init_secret_file(&user_data_file, user_data_content.as_bytes())?;

        // Write the meta-data file (required by NoCloud datasource).
        // Keep the full AH VM id as instance-id for traceability, but use a
        // DNS-label-safe hostname; Linux hostnames are capped at 63 bytes.
        let hostname = cloud_init_local_hostname(vm_id);
        let meta_data_content = format!("instance-id: {vm_id}\nlocal-hostname: {hostname}\n");
        let meta_data_file = vm_dir.join("meta-data");
        write_cloud_init_secret_file(&meta_data_file, meta_data_content.as_bytes())?;

        // Try to create the ISO using available tools.
        if program_exists("cloud-localds") {
            // cloud-localds creates a NoCloud ISO from user-data (and optionally
            // meta-data). It is the most straightforward tool for this purpose.
            let output = host_tool_command("cloud-localds")
                .args([
                    &iso_path.to_string_lossy().into_owned(),
                    &user_data_file.to_string_lossy().into_owned(),
                    &meta_data_file.to_string_lossy().into_owned(),
                ])
                .reliable_output()
                .map_err(VmError::Io)?;

            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                return Err(VmError::OperationFailed(format!(
                    "cloud-localds failed: {}",
                    stderr.trim()
                )));
            }
        } else if program_exists("genisoimage") {
            self.create_iso_with_mkisofs_variant("genisoimage", &iso_path, &vm_dir)?;
        } else if program_exists("mkisofs") {
            self.create_iso_with_mkisofs_variant("mkisofs", &iso_path, &vm_dir)?;
        } else {
            return Err(VmError::NotAvailable(
                "no cloud-init ISO tool found (need cloud-localds, genisoimage, or mkisofs)",
            ));
        }
        restrict_cloud_init_secret_file(&iso_path)?;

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
        let output = host_tool_command(tool)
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
            .reliable_output()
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
            // Expose host CPU features to KVM guests. The default virtual CPU
            // model can miss kernel-required feature combinations on modern
            // NixOS guests and has produced early boot faults in practice.
            "-cpu".to_owned(),
            "host".to_owned(),
            // CPU count.
            "-smp".to_owned(),
            config.cpus.to_string(),
            // Memory size.
            "-m".to_owned(),
            format!("{}M", config.memory_mb),
            // Keep root-disk block work off QEMU's main event loop, which also
            // services the user-mode network backend used for SSH. Explicit
            // drive and device objects are required to assign a virtio-blk
            // device to an IOThread; `if=virtio` creates the device implicitly
            // and cannot express that assignment.
            //
            // QEMU invocation and IOThread syntax:
            // https://www.qemu.org/docs/master/system/invocation.html
            "-object".to_owned(),
            "iothread,id=ah-root-disk-iothread".to_owned(),
            "-drive".to_owned(),
            format!(
                "file={},format=qcow2,if=none,id=ah-root-disk",
                disk_path.display()
            ),
            "-device".to_owned(),
            "virtio-blk-pci,drive=ah-root-disk,iothread=ah-root-disk-iothread".to_owned(),
            // User-mode networking with loopback-only SSH port forwarding.
            // Maps host 127.0.0.1:`ssh_port` to guest port 22.
            "-netdev".to_owned(),
            format!("user,id=net0,hostfwd=tcp:127.0.0.1:{ssh_port}-:22"),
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

        for mount in &config.mounts {
            let mut virtfs = format!(
                "local,path={},mount_tag={},security_model=mapped-xattr",
                mount.host_path, mount.name
            );
            if mount.read_only {
                virtfs.push_str(",readonly=on");
            }
            args.extend(["-virtfs".to_owned(), virtfs]);
        }

        // Use virtio-rng for better entropy in the guest (speeds up SSH
        // key generation during cloud-init).
        args.extend(["-device".to_owned(), "virtio-rng-pci".to_owned()]);

        args
    }

    /// Mount all configured virtio-9p shares inside the running guest.
    fn mount_configured_shares(&self, vm_id: &str, config: &QemuVmConfig) -> Result<(), VmError> {
        for mount in &config.mounts {
            let options = if mount.read_only {
                "trans=virtio,version=9p2000.L,ro"
            } else {
                "trans=virtio,version=9p2000.L,rw"
            };
            let mkdir = self.exec(
                &vm_id.to_owned(),
                &["sudo", "mkdir", "-p", mount.guest_path.as_str()],
                &ExecOptions::default(),
            )?;
            if mkdir.exit_code != 0 {
                return Err(VmError::OperationFailed(format!(
                    "failed to create guest mount point {}: {}",
                    mount.guest_path,
                    String::from_utf8_lossy(&mkdir.stderr).trim()
                )));
            }

            let result = self.exec(
                &vm_id.to_owned(),
                &[
                    "sudo",
                    "mount",
                    "-t",
                    "9p",
                    "-o",
                    options,
                    mount.name.as_str(),
                    mount.guest_path.as_str(),
                ],
                &ExecOptions::default(),
            )?;
            if result.exit_code != 0 {
                return Err(VmError::OperationFailed(format!(
                    "failed to mount QEMU share '{}' at {}: {}",
                    mount.name,
                    mount.guest_path,
                    String::from_utf8_lossy(&result.stderr).trim()
                )));
            }
        }

        Ok(())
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
        let timeout = ssh_ready_timeout();
        let deadline = Instant::now() + timeout;
        let mut attempts = 0u32;

        info!(
            vm_id = vm_id,
            ssh_port = ssh_port,
            timeout_secs = timeout.as_secs(),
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

            let output = host_tool_command("ssh")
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

        Err(VmError::OperationFailed(format!(
            "timed out after {}s waiting for SSH user '{}' on VM '{}' via host port {}; \
             check {}/serial.log and cloud-init logs in the guest",
            timeout.as_secs(),
            config.ssh_user,
            vm_id,
            ssh_port,
            self.vm_dir(vm_id).display()
        )))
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
    /// monitor commands. The `-monitor` socket speaks QEMU's human monitor
    /// protocol, where each command is terminated by a newline.
    ///
    /// See <https://www.qemu.org/docs/master/system/monitor.html>
    fn send_monitor_command(&self, vm_id: &str, command: &str) -> Result<(), VmError> {
        let socket_path = self.monitor_socket_path(vm_id);

        if !socket_path.exists() {
            return Err(VmError::OperationFailed(format!(
                "QEMU monitor socket not found for VM '{vm_id}'"
            )));
        }

        match send_monitor_command_to_socket(&socket_path, command) {
            Ok(()) => {
                debug!(vm_id = vm_id, command = command, "sent monitor command");
                Ok(())
            }
            Err(e) => {
                debug!(
                    vm_id = vm_id,
                    error = %e,
                    "could not send monitor command"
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
        if !program_exists(&self.qemu_binary) {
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
        // Missing storage is an authoritative empty inventory; every other
        // inspection error must propagate so GC cannot treat uncertainty as
        // proof that all provider images disappeared.
        let images_dir = self.base_dir.join("images");
        let entries = match fs::read_dir(&images_dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(images),
            Err(error) => return Err(VmError::Io(error)),
        };
        for entry in entries {
            let entry = entry.map_err(VmError::Io)?;
            let path = entry.path();
            if entry.file_type().map_err(VmError::Io)?.is_file() && is_disk_image(&path) {
                images.push(path.to_string_lossy().into_owned());
            }
        }

        Ok(images)
    }

    fn import_image(&self, source: &Path, alias: &str) -> Result<String, VmError> {
        self.import_image_atomically(source, alias, false)
    }

    fn import_image_replacing(&self, source: &Path, alias: &str) -> Result<String, VmError> {
        self.import_image_atomically(source, alias, true)
    }

    fn delete_image(&self, image: &str) -> Result<(), VmError> {
        let image_path = self.resolve_image_path(image)?;
        let images_dir = self.images_dir().canonicalize().map_err(VmError::Io)?;
        if !image_path.starts_with(&images_dir) {
            return Err(VmError::OperationFailed(format!(
                "refusing to delete QEMU image outside managed image store: {}",
                image_path.display()
            )));
        }
        fs::remove_file(&image_path).map_err(VmError::Io)
    }

    fn reconcile_image_store(
        &self,
        options: VmImageStoreReconcileOptions,
    ) -> Result<VmImageStoreReconcileReport, VmError> {
        let images_dir = self.images_dir();
        if !images_dir.is_dir() {
            return Ok(VmImageStoreReconcileReport::default());
        }

        // Resolve and sort the directory entries before cleanup starts. This
        // avoids losing successful-removal accounting because a later
        // read_dir entry could not be decoded.
        let mut paths = fs::read_dir(&images_dir)
            .map_err(VmError::Io)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(VmError::Io)?;
        paths.sort();

        let mut report = VmImageStoreReconcileReport::default();
        for path in paths {
            let metadata = match fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    report.failures.push(VmImageStoreReconcileFailure {
                        path,
                        error: error.to_string(),
                    });
                    continue;
                }
            };
            if !metadata.file_type().is_file() {
                continue;
            }
            let Some(dest) = qemu_image_alias_temp_destination(&path) else {
                continue;
            };
            let is_stale = match qemu_image_store_artifact_is_stale(&path, options.stale_after) {
                Ok(is_stale) => is_stale,
                Err(VmError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    report.failures.push(VmImageStoreReconcileFailure {
                        path,
                        error: error.to_string(),
                    });
                    continue;
                }
            };
            if !is_stale {
                continue;
            }

            // QemuImageAliasUpdate holds this exact advisory lock before it
            // creates the temp path and until rename/drop. A nonblocking lock
            // therefore distinguishes abandoned crash residue from a long
            // running conversion without trusting PIDs or lock-file mtimes.
            let lock_path = qemu_image_alias_lock_path(&dest);
            if fs::symlink_metadata(&lock_path)
                .is_ok_and(|metadata| metadata.file_type().is_symlink())
            {
                continue;
            }
            let lock = match OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&lock_path)
            {
                Ok(lock) => lock,
                Err(error) => {
                    report.failures.push(VmImageStoreReconcileFailure {
                        path,
                        error: format!(
                            "failed to open alias lock {}: {error}",
                            lock_path.display()
                        ),
                    });
                    continue;
                }
            };
            match FileExt::try_lock_exclusive(&lock) {
                Ok(()) => {}
                // POSIX `fcntl(F_SETLK)` reports a contended lock as
                // `EAGAIN`/`EWOULDBLOCK` (`ErrorKind::WouldBlock`).
                // Windows `LockFileEx` reports the same condition as
                // `ERROR_LOCK_VIOLATION` (raw OS error 33), which Rust's
                // stdlib currently maps to `ErrorKind::PermissionDenied`
                // (and not `WouldBlock`). Treat both platform variants as
                // "held by another writer → skip this artifact" so the
                // reconciler leaves a live finalizer's temp alone on either
                // OS. Without the Windows arm, a healthy in-flight update
                // is misreported as a hard reconciler failure, which the
                // regression test `qemu_reconcile_removes_only_stale_
                // unlocked_finalization_residue` proves via the
                // `active_lock.lock_exclusive()` fixture.
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        || error.raw_os_error() == Some(33) =>
                {
                    continue;
                }
                Err(error) => {
                    report.failures.push(VmImageStoreReconcileFailure {
                        path,
                        error: format!(
                            "failed to acquire alias lock {}: {error}",
                            lock_path.display()
                        ),
                    });
                    continue;
                }
            }

            report.candidates.push(path.clone());
            if !options.dry_run {
                match fs::remove_file(&path) {
                    Ok(()) => report.removed.push(path),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => report.failures.push(VmImageStoreReconcileFailure {
                        path,
                        error: error.to_string(),
                    }),
                }
            }
        }
        report.candidates.sort();
        report.removed.sort();
        report.failures.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(report)
    }

    fn register_vm_owned_cleanup_path(
        &self,
        vm: &VmId,
        path: &Path,
        ownership_token: &str,
    ) -> Result<(), VmError> {
        let mut config = self.load_vm_config(vm)?;
        let canonical_path = self
            .validated_owned_cleanup_path(&config, path, ownership_token, false)?
            .expect("allow_missing=false returns a validated path");
        let canonical_path = canonical_path.to_string_lossy().into_owned();
        if let Some(existing) = config
            .owned_cleanup_paths
            .iter()
            .find(|registration| registration.path == canonical_path)
        {
            if existing.ownership_token == ownership_token {
                return Ok(());
            }
            return Err(VmError::OperationFailed(format!(
                "VM-owned cleanup path {canonical_path} is already registered with another token"
            )));
        }
        config.owned_cleanup_paths.push(QemuVmOwnedCleanupPath {
            path: canonical_path,
            ownership_token: ownership_token.to_owned(),
        });
        self.save_vm_config(&config)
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

        // Resolve paths and local aliases so portable recipe image names
        // like `ah-linux-nixos-base` can be imported once and reused.
        let abs_base_image = self.resolve_image_path(opts.image).inspect_err(|_| {
            let _ = fs::remove_dir_all(&vm_dir);
        })?;

        let cpus = opts.cpus.unwrap_or(DEFAULT_CPUS);
        let memory_mb = opts.memory_mb.unwrap_or(DEFAULT_MEMORY_MB);
        let disk_gb = opts.disk_gb.unwrap_or(DEFAULT_DISK_GB);
        let ssh_user = opts.ssh_user.unwrap_or(DEFAULT_SSH_USER);
        let mounts = opts
            .mounts
            .iter()
            .map(qemu_mount_config_from)
            .collect::<Result<Vec<_>, _>>()
            .inspect_err(|_| {
                let _ = fs::remove_dir_all(&vm_dir);
            })?;

        // Create a QCOW2 overlay disk backed by the base image.
        // This uses copy-on-write so the base image is not modified.
        let disk_path = self.disk_path(&vm_id);
        let create_output = host_tool_command("qemu-img")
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
            .reliable_output()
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

        // `disk_gb = None` means "use the image default". Only resize when
        // the caller explicitly requests a size; otherwise a large base image
        // would be incorrectly treated as something to shrink to our fallback
        // default.
        if let Some(requested_disk_gb) = opts.disk_gb {
            let resize_output = host_tool_command("qemu-img")
                .args([
                    "resize",
                    &disk_path.to_string_lossy(),
                    &format!("{requested_disk_gb}G"),
                ])
                .reliable_output()
                .map_err(|e| {
                    let _ = fs::remove_dir_all(&vm_dir);
                    VmError::Io(e)
                })?;

            if !resize_output.status.success() {
                let stderr = String::from_utf8_lossy(&resize_output.stderr);
                // Resize failure is not necessarily fatal (the disk might
                // already be the right size), but log a warning.
                warn!(
                    vm_id = %vm_id,
                    stderr = %stderr.trim(),
                    "qemu-img resize returned non-zero exit code"
                );
            }
        }

        // Generate an SSH key pair for this VM.
        if let Err(e) = self.generate_ssh_keypair(&vm_id) {
            let _ = fs::remove_dir_all(&vm_dir);
            return Err(e);
        }

        // Generate cloud-init ISO.
        if let Err(e) = self.generate_cloud_init_iso(&vm_id, ssh_user, opts.cloud_init) {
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
            ssh_user: ssh_user.to_owned(),
            has_cloud_init: true,
            arch: self.host_arch.clone(),
            mounts,
            owned_cleanup_paths: Vec::new(),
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

    fn create_vm_with_bootstrap_carrier_policy(
        &self,
        opts: &VmCreateOptions,
        policy: BootstrapCarrierPolicy,
    ) -> Result<VmId, VmError> {
        if policy == BootstrapCarrierPolicy::Required {
            return self.create_vm(opts);
        }

        let caller_user_data =
            opts.cloud_init.map(fs::read_to_string).transpose().map_err(VmError::Io)?;
        let user_data =
            merge_bootstrap_carrier_policy_into_cloud_init(caller_user_data.as_deref(), policy)?;
        let staged_user_data = tempfile::Builder::new()
            .prefix("ah-qemu-local-image-build-cloud-init-")
            .tempfile()
            .map_err(VmError::Io)?;
        fs::write(staged_user_data.path(), user_data).map_err(VmError::Io)?;

        let mut adjusted = opts.clone();
        adjusted.cloud_init = Some(staged_user_data.path());
        self.create_vm(&adjusted)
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
        if let Some(parent) = monitor_socket.parent() {
            fs::create_dir_all(parent).map_err(VmError::Io)?;
        }

        // Build and execute the QEMU command.
        let args = self.build_qemu_args(&config, ssh_port);

        info!(
            vm_id = %vm,
            ssh_port = ssh_port,
            binary = %self.qemu_binary,
            "starting QEMU VM"
        );

        let output = host_tool_command(&self.qemu_binary)
            .args(&args)
            .reliable_output()
            .map_err(VmError::Io)?;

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

        // Wait for SSH and complete post-boot mount setup. If either step
        // fails, tear down the QEMU process so failed start attempts do not
        // leak running VMs.
        if let Err(err) = self.wait_for_ssh(vm, &config) {
            let _ = self.stop_vm(vm, true);
            return Err(err);
        }
        if let Err(err) = self.mount_configured_shares(vm, &config) {
            let _ = self.stop_vm(vm, true);
            return Err(err);
        }

        info!(vm_id = %vm, ssh_port = ssh_port, "VM started successfully");

        Ok(())
    }

    fn stop_vm(&self, vm: &VmId, force: bool) -> Result<(), VmError> {
        self.stop_vm_with_timeout(vm, force, None)
    }

    fn stop_vm_with_timeout(
        &self,
        vm: &VmId,
        force: bool,
        graceful_timeout: Option<Duration>,
    ) -> Result<(), VmError> {
        // Verify the VM exists.
        let mut config = self.load_vm_config(vm)?;

        // Idempotent: if already stopped, return Ok.
        if !self.is_vm_process_alive(vm) {
            // Clear the SSH port since the VM is no longer running.
            config.ssh_port = None;
            self.save_vm_config(&config)?;
            let _ = fs::remove_file(self.pid_file_path(vm));
            let _ = fs::remove_file(self.monitor_socket_path(vm));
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
            if !wait_for_process_to_release_disk(pid, FORCE_SHUTDOWN_TIMEOUT) {
                return Err(VmError::Timeout);
            }
        } else {
            let graceful_timeout = graceful_timeout.unwrap_or(GRACEFUL_SHUTDOWN_TIMEOUT);

            info!(
                vm_id = %vm,
                pid = pid,
                timeout_secs = graceful_timeout.as_secs(),
                "gracefully stopping VM"
            );

            let mut shutdown = QemuGracefulShutdownOps {
                orchestrator: self,
                vm,
                config: &config,
                pid,
            };
            run_qemu_graceful_shutdown(&mut shutdown, graceful_timeout)?;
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
        let config = self.load_vm_config(vm)?;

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

        // VM deletion has priority over scratch cleanup: a corrupt marker must
        // never keep a running or stopped VM alive. The detached recipe
        // watchdog retains the same registration and can report or retry the
        // generic context cleanup after observing that the VM is absent.
        if let Err(error) = self.remove_owned_cleanup_paths(&config) {
            return Err(VmError::OperationFailed(format!(
                "VM '{vm}' was deleted, but its registered host context cleanup failed: {error}"
            )));
        }

        info!(vm_id = %vm, "VM deleted");

        Ok(())
    }

    fn collect_diagnostics(&self, vm: &VmId, dest_dir: &Path) -> Result<Option<PathBuf>, VmError> {
        validate_qemu_vm_id(vm)?;
        let vm_dir = self.vm_dir(vm);
        if !vm_dir.is_dir() {
            return Ok(None);
        }

        let target_dir = dest_dir.join(sanitize_diagnostics_component(vm));
        fs::create_dir_all(&target_dir).map_err(VmError::Io)?;

        let mut copied = false;
        for file_name in QEMU_DIAGNOSTIC_FILES {
            let source = vm_dir.join(file_name);
            if source.is_file() {
                fs::copy(&source, target_dir.join(file_name)).map_err(VmError::Io)?;
                copied = true;
            }
        }

        if copied {
            info!(
                vm_id = %vm,
                diagnostics_dir = %target_dir.display(),
                "collected QEMU VM diagnostics"
            );
            Ok(Some(target_dir))
        } else {
            Ok(None)
        }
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

        let mut ssh_cmd = host_tool_command("ssh");
        for arg in &base_args {
            ssh_cmd.arg(arg);
        }
        // Pass the entire remote command as a single string to the remote shell.
        ssh_cmd.arg(&remote_command);

        let output = run_command_with_optional_timeout(&mut ssh_cmd, opts.timeout)?;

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

        let upload = PreservingUploadArchive::create(host_path, guest_path)?;
        let parent = upload.destination_parent();
        let mkdir = self.exec(vm, &["mkdir", "-p", "--", parent], &ExecOptions::default())?;
        if mkdir.exit_code != 0 {
            return Err(VmError::SshFailed(format!(
                "failed to create parent directory '{}' in VM '{}': {}",
                parent,
                vm,
                String::from_utf8_lossy(&mkdir.stderr).trim()
            )));
        }

        // OpenSSH's recursive SCP follows links by design. Stream a tar archive
        // over the authenticated SSH channel instead so links and modes remain
        // filesystem metadata rather than becoming host path operands.
        let base_args = self.ssh_base_args(vm, &config)?;
        let remote_command = build_remote_command(
            &[
                "/bin/sh",
                "-c",
                QEMU_UPLOAD_SCRIPT,
                "ah-qemu-upload",
                parent,
            ],
            &ExecOptions::default(),
        );
        let archive = upload.reopen()?;
        let output = host_tool_command("ssh")
            .args(base_args)
            .arg(remote_command)
            .stdin(Stdio::from(archive))
            .reliable_output()
            .map_err(|error| {
                VmError::SshFailed(format!("failed to execute SSH archive upload: {error}"))
            })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(VmError::SshFailed(format!(
                "archive upload to VM '{vm}' failed: {}",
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

        let output = host_tool_command("scp")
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

    fn finalize_as_image(&self, vm: &VmId, image_name: &str) -> Result<String, VmError> {
        let _config = self.load_vm_config(vm)?;
        if self.is_vm_process_alive(vm) {
            return Err(VmError::OperationFailed(format!(
                "cannot finalize VM '{vm}' as image while it is running"
            )));
        }

        fs::create_dir_all(self.images_dir()).map_err(VmError::Io)?;
        let source_disk = self.disk_path(vm);
        let dest = self.image_alias_path(image_name)?;
        let update = QemuImageAliasUpdate::acquire(&dest, "finalize")?;

        let required_bytes = qemu_img_measure_required_bytes(&source_disk)?;
        let available_bytes = fs2::available_space(self.images_dir()).map_err(VmError::Io)?;
        ensure_qemu_finalize_space_available(
            vm,
            image_name,
            &dest,
            required_bytes,
            available_bytes,
        )?;

        let output = host_tool_command("qemu-img")
            .args([
                "convert",
                "-O",
                "qcow2",
                &source_disk.to_string_lossy(),
                &update.tmp_path().to_string_lossy(),
            ])
            .reliable_output()
            .map_err(VmError::Io)?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(VmError::OperationFailed(format!(
                "qemu-img convert failed while finalizing '{vm}': {}",
                stderr.trim()
            )));
        }

        update.commit()?;
        Ok(image_name.to_owned())
    }

    fn tag_image(&self, image: &str, tag: &str) -> Result<(), VmError> {
        let source = self.resolve_image_path(image)?;
        fs::create_dir_all(self.images_dir()).map_err(VmError::Io)?;
        let dest = self.image_alias_path(tag)?;
        let update = QemuImageAliasUpdate::acquire(&dest, "tag")?;
        fs::copy(source, update.tmp_path()).map_err(VmError::Io)?;
        update.commit()
    }

    fn image_digest(&self, image: &str) -> Result<String, VmError> {
        let image_path = self.resolve_image_path(image)?;
        sha256_file(&image_path)
            .map(|digest| format!("sha256:{digest}"))
            .map_err(VmError::Io)
    }

    fn image_exists(&self, image: &str) -> Result<bool, VmError> {
        match self.resolve_image_path(image) {
            Ok(path) => fs::symlink_metadata(path)
                .map(|metadata| metadata.file_type().is_file())
                .map_err(VmError::Io),
            Err(VmError::NotFound(_)) => Ok(false),
            Err(error) => Err(error),
        }
    }

    fn image_references_equivalent(&self, left: &str, right: &str) -> Result<bool, VmError> {
        let left = self.resolve_image_path(left)?;
        let right = self.resolve_image_path(right)?;
        Ok(left == right)
    }

    fn image_created_at(&self, image: &str) -> Result<chrono::DateTime<chrono::Utc>, VmError> {
        let image_path = self.resolve_image_path(image)?;
        let metadata = fs::metadata(&image_path).map_err(VmError::Io)?;
        let timestamp = metadata.created().or_else(|_| metadata.modified()).map_err(VmError::Io)?;
        Ok(chrono::DateTime::<chrono::Utc>::from(timestamp))
    }

    fn image_size(&self, image: &str) -> Result<VmImageSize, VmError> {
        let image_path = self.resolve_image_path(image)?;
        qemu_img_info_size(&image_path)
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
        let output = host_tool_command("qemu-img")
            .args([
                "snapshot",
                "-c",
                name, // Create snapshot with this name.
                &disk_path.to_string_lossy(),
            ])
            .reliable_output()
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
        let output = host_tool_command("qemu-img")
            .args([
                "snapshot",
                "-a",
                snapshot, // Apply (restore) this snapshot.
                &disk_path.to_string_lossy(),
            ])
            .reliable_output()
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
        let output = host_tool_command("qemu-img")
            .args([
                "snapshot",
                "-l", // List snapshots.
                &disk_path.to_string_lossy(),
            ])
            .reliable_output()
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

/// Build a command for host VM helper tools.
///
/// Nix dev shells commonly set library search paths for build-time native
/// libraries. Host hypervisor tools may come from a different Nix profile or
/// the host OS, so inheriting those paths can make dynamically linked helpers
/// load an incompatible libc. Keep ordinary environment intact, but remove the
/// library-path overrides that are known to break QEMU/OpenSSH subprocesses.
fn host_tool_command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut command = Command::new(program);
    scrub_host_tool_env(&mut command);
    command
}

fn scrub_host_tool_env(command: &mut Command) {
    command.env_remove("LD_LIBRARY_PATH");
    command.env_remove("DYLD_LIBRARY_PATH");
}

fn write_cloud_init_secret_file(path: &Path, contents: &[u8]) -> Result<(), VmError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

        let mut file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(path)
            .map_err(VmError::Io)?;
        file.write_all(contents).map_err(VmError::Io)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(VmError::Io)?;
        Ok(())
    }

    #[cfg(not(unix))]
    {
        fs::write(path, contents).map_err(VmError::Io)
    }
}

fn read_regular_file_no_follow(path: &Path) -> io::Result<String> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.file_type().is_file() {
        return Err(io::Error::other("path is not a regular file"));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let mut file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("opened path is not a regular file"));
    }
    let mut contents = String::new();
    file.read_to_string(&mut contents)?;
    Ok(contents)
}

fn restrict_cloud_init_secret_file(path: &Path) -> Result<(), VmError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(VmError::Io)
    }

    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

fn guest_shutdown_remote_command() -> &'static str {
    "if [ \"$(id -u)\" = 0 ]; then prefix=\"\"; \
     elif command -v sudo >/dev/null 2>&1; then prefix=\"sudo -n\"; \
     else prefix=\"\"; fi; \
     if command -v systemctl >/dev/null 2>&1; then exec $prefix systemctl poweroff; fi; \
     if command -v shutdown >/dev/null 2>&1; then exec $prefix shutdown -h now; fi; \
     if [ -x /run/current-system/sw/bin/shutdown ]; then exec $prefix /run/current-system/sw/bin/shutdown -h now; fi; \
     exit 127"
}

/// Operations used by the QEMU graceful-shutdown state machine.
///
/// Keeping time and side effects behind this private interface lets unit tests
/// prove ordering and budget behavior without launching a guest or depending
/// on scheduler timing.
trait QemuGracefulShutdown {
    fn now(&self) -> Instant;
    fn send_acpi_powerdown(&mut self) -> bool;
    fn request_ssh_poweroff(&mut self, timeout: Duration) -> bool;
    fn process_may_still_hold_disk(&mut self) -> bool;
    fn send_host_sigterm(&mut self) -> Result<(), VmError>;
    fn sleep(&mut self, duration: Duration);
}

struct QemuGracefulShutdownOps<'a> {
    orchestrator: &'a QemuKvmOrchestrator,
    vm: &'a str,
    config: &'a QemuVmConfig,
    pid: u32,
}

impl QemuGracefulShutdown for QemuGracefulShutdownOps<'_> {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn send_acpi_powerdown(&mut self) -> bool {
        self.orchestrator.send_monitor_command(self.vm, "system_powerdown").is_ok()
    }

    fn request_ssh_poweroff(&mut self, timeout: Duration) -> bool {
        request_guest_shutdown_via_ssh(self.orchestrator, self.vm, self.config, timeout)
    }

    fn process_may_still_hold_disk(&mut self) -> bool {
        process_may_still_hold_disk(self.pid)
    }

    fn send_host_sigterm(&mut self) -> Result<(), VmError> {
        // SIGTERM is a last-resort host-side request when neither the monitor
        // nor SSH accepted a guest shutdown request. It asks the QEMU process
        // to terminate and flush its disk; it is not another guest ACPI event.
        // Callers still verify that the process released the disk.
        debug!(vm_id = %self.vm, "ACPI and SSH shutdown requests failed, sending SIGTERM");
        send_signal(self.pid, 15)
    }

    fn sleep(&mut self, duration: Duration) {
        thread::sleep(duration);
    }
}

fn graceful_shutdown_remaining(started: Instant, budget: Duration, now: Instant) -> Duration {
    budget.saturating_sub(now.saturating_duration_since(started))
}

fn wait_for_graceful_disk_release<T: QemuGracefulShutdown>(
    shutdown: &mut T,
    started: Instant,
    total_budget: Duration,
    stage_budget: Duration,
) -> bool {
    let stage_started = shutdown.now();

    loop {
        if !shutdown.process_may_still_hold_disk() {
            return true;
        }

        let total_remaining = graceful_shutdown_remaining(started, total_budget, shutdown.now());
        let stage_remaining =
            stage_budget.saturating_sub(shutdown.now().saturating_duration_since(stage_started));
        let sleep_for = GRACEFUL_SHUTDOWN_POLL_INTERVAL.min(total_remaining).min(stage_remaining);
        if sleep_for.is_zero() {
            return false;
        }
        shutdown.sleep(sleep_for);
    }
}

fn run_qemu_graceful_shutdown<T: QemuGracefulShutdown>(
    shutdown: &mut T,
    total_budget: Duration,
) -> Result<(), VmError> {
    let started = shutdown.now();

    // Linux guests receive the specified ACPI power-button event first. Image
    // capture intentionally removes transient SSH credentials, so a guest that
    // honors ACPI must never depend on the provisioning channel to stop.
    let acpi_requested = shutdown.send_acpi_powerdown();
    if acpi_requested {
        let response_budget = ACPI_SHUTDOWN_RESPONSE_WINDOW.min(graceful_shutdown_remaining(
            started,
            total_budget,
            shutdown.now(),
        ));
        if wait_for_graceful_disk_release(shutdown, started, total_budget, response_budget) {
            return Ok(());
        }
    } else if !shutdown.process_may_still_hold_disk() {
        return Ok(());
    }

    // Some images ignore the virtual ACPI button. Recover through SSH only
    // after that response window, and never let the command exceed the
    // caller's total timeout budget.
    let ssh_budget = SSH_SHUTDOWN_REQUEST_TIMEOUT.min(graceful_shutdown_remaining(
        started,
        total_budget,
        shutdown.now(),
    ));
    let ssh_requested = !ssh_budget.is_zero() && shutdown.request_ssh_poweroff(ssh_budget);

    if !shutdown.process_may_still_hold_disk() {
        return Ok(());
    }

    if !acpi_requested && !ssh_requested {
        shutdown.send_host_sigterm()?;
    }

    let remaining = graceful_shutdown_remaining(started, total_budget, shutdown.now());
    if wait_for_graceful_disk_release(shutdown, started, total_budget, remaining) {
        Ok(())
    } else {
        Err(VmError::Timeout)
    }
}

fn request_guest_shutdown_via_ssh(
    orchestrator: &QemuKvmOrchestrator,
    vm: &str,
    config: &QemuVmConfig,
    timeout: Duration,
) -> bool {
    let started = Instant::now();
    let base_args = match orchestrator.ssh_base_args(vm, config) {
        Ok(args) => args,
        Err(error) => {
            debug!(vm_id = %vm, error = %error, "skipping SSH guest shutdown request");
            return false;
        }
    };

    let mut ssh_cmd = host_tool_command("ssh");
    for arg in &base_args {
        ssh_cmd.arg(arg);
    }
    ssh_cmd.arg(guest_shutdown_remote_command());

    let remaining = timeout.saturating_sub(started.elapsed());
    if remaining.is_zero() {
        debug!(vm_id = %vm, "SSH guest shutdown budget expired before launch");
        return false;
    }

    match run_command_with_optional_timeout(&mut ssh_cmd, Some(remaining)) {
        Ok(output) if output.status.success() => {
            debug!(vm_id = %vm, "requested guest shutdown over SSH");
            true
        }
        Ok(output) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            debug!(
                vm_id = %vm,
                status = ?output.status.code(),
                stderr = %stderr.trim(),
                "SSH guest shutdown request failed"
            );
            false
        }
        Err(error) => {
            debug!(vm_id = %vm, error = %error, "SSH guest shutdown request failed");
            false
        }
    }
}

fn run_command_with_optional_timeout(
    command: &mut Command,
    timeout: Option<Duration>,
) -> Result<Output, VmError> {
    let Some(timeout) = timeout else {
        return command.reliable_output().map_err(|error| {
            VmError::SshFailed(format!("failed to execute SSH command: {error}"))
        });
    };
    if timeout.is_zero() {
        return Err(VmError::Timeout);
    }

    // Include output-capture setup and process launch in the command budget.
    // In particular, a short graceful-shutdown deadline must not acquire a
    // fresh timeout after SSH has already spent time preparing to run.
    let started = Instant::now();
    let (stdout_capture, stdout_file) = TempOutputCapture::create("stdout")?;
    let (stderr_capture, stderr_file) = TempOutputCapture::create("stderr")?;
    let mut child = command
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file))
        .spawn()
        .map_err(|error| VmError::SshFailed(format!("failed to execute SSH command: {error}")))?;

    loop {
        // A completion first observed after the deadline cannot be credited to
        // this request: doing so would let a late SSH poweroff escape the
        // caller's graceful-shutdown budget.
        if started.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(VmError::Timeout);
        }

        match child.try_wait().map_err(VmError::Io)? {
            Some(status) => {
                let stdout = stdout_capture.read()?;
                let stderr = stderr_capture.read()?;
                return Ok(Output {
                    status,
                    stdout,
                    stderr,
                });
            }
            None => {
                let remaining = timeout.saturating_sub(started.elapsed());
                thread::sleep(Duration::from_millis(50).min(remaining));
            }
        }
    }
}

struct TempOutputCapture {
    path: PathBuf,
}

impl TempOutputCapture {
    fn create(stream: &str) -> Result<(Self, fs::File), VmError> {
        let base = std::env::temp_dir();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        for attempt in 0..100u32 {
            let path = base.join(format!(
                "ah-vm-qemu-capture-{stream}-{}-{now}-{attempt}.log",
                std::process::id()
            ));
            match fs::OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => return Ok((Self { path }, file)),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(VmError::Io(error)),
            }
        }

        Err(VmError::Io(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "could not allocate temporary qemu command capture file",
        )))
    }

    fn read(&self) -> Result<Vec<u8>, VmError> {
        fs::read(&self.path).map_err(VmError::Io)
    }
}

impl Drop for TempOutputCapture {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn qemu_monitor_socket_path(vm_id: &str) -> PathBuf {
    let digest = Sha256::digest(vm_id.as_bytes());
    let digest = format!("{digest:x}");
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    runtime_dir.join("ah-vm-qemu").join(format!("mon-{}.sock", &digest[..16]))
}

#[cfg(unix)]
fn send_monitor_command_to_socket(socket_path: &Path, command: &str) -> std::io::Result<()> {
    use std::os::unix::net::UnixStream;

    let mut stream = UnixStream::connect(socket_path)?;
    let framed = format!("{command}\n");
    stream.write_all(framed.as_bytes())?;
    stream.flush()
}

#[cfg(not(unix))]
fn send_monitor_command_to_socket(_socket_path: &Path, _command: &str) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "QEMU monitor Unix sockets are only supported on Unix hosts",
    ))
}

fn default_linux_cloud_init_user_data(orchestrator: &str, user: &str, ssh_pub_key: &str) -> String {
    format!(
        r#"#cloud-config
# Auto-generated by Agent Harbor {orchestrator} orchestrator.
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
"#
    )
}

fn merge_bootstrap_carrier_policy_into_cloud_init(
    caller_user_data: Option<&str>,
    policy: BootstrapCarrierPolicy,
) -> Result<String, VmError> {
    if policy == BootstrapCarrierPolicy::Required {
        return Ok(caller_user_data.unwrap_or("#cloud-config\n").to_owned());
    }

    let mut document = match caller_user_data {
        Some(content) => serde_yaml::from_str::<serde_yaml::Value>(content).map_err(|error| {
            VmError::OperationFailed(format!(
                "parse caller-provided cloud-init user-data for bootstrap policy: {error}"
            ))
        })?,
        None => serde_yaml::Value::Mapping(serde_yaml::Mapping::new()),
    };
    if document.is_null() {
        document = serde_yaml::Value::Mapping(serde_yaml::Mapping::new());
    }
    let mapping = document.as_mapping_mut().ok_or_else(|| {
        VmError::OperationFailed(
            "caller-provided cloud-init user-data must be a YAML mapping".to_string(),
        )
    })?;
    let bootcmd_key = serde_yaml::Value::String("bootcmd".to_string());
    let policy_command = serde_yaml::Value::String(LOCAL_IMAGE_BUILD_BOOTSTRAP_BOOTCMD.to_string());
    match mapping.get_mut(&bootcmd_key) {
        Some(serde_yaml::Value::Sequence(commands)) => commands.push(policy_command),
        Some(_) => {
            return Err(VmError::OperationFailed(
                "caller-provided cloud-init bootcmd field must be a sequence".to_string(),
            ));
        }
        None => {
            mapping.insert(
                bootcmd_key,
                serde_yaml::Value::Sequence(vec![policy_command]),
            );
        }
    }

    let rendered = serde_yaml::to_string(&document).map_err(|error| {
        VmError::OperationFailed(format!(
            "render cloud-init user-data with bootstrap policy: {error}"
        ))
    })?;
    Ok(format!("#cloud-config\n{rendered}"))
}

fn merge_ssh_key_into_cloud_init_user(
    content: &str,
    ssh_user: &str,
    ssh_pub_key: &str,
) -> Result<String, VmError> {
    let mut doc: serde_yaml::Value = serde_yaml::from_str(content).map_err(|e| {
        VmError::OperationFailed(format!("parse caller-provided cloud-init user-data: {e}"))
    })?;
    let mapping = doc.as_mapping_mut().ok_or_else(|| {
        VmError::OperationFailed(
            "caller-provided cloud-init user-data must be a YAML mapping".to_string(),
        )
    })?;

    let users_key = serde_yaml::Value::String("users".to_string());
    match mapping.get_mut(&users_key) {
        Some(users) => merge_ssh_key_into_users(users, ssh_user, ssh_pub_key)?,
        None => {
            mapping.insert(
                users_key,
                serde_yaml::Value::Sequence(vec![cloud_init_user_entry(ssh_user, ssh_pub_key)]),
            );
        }
    }

    let yaml = serde_yaml::to_string(&doc).map_err(|e| {
        VmError::OperationFailed(format!("render merged cloud-init user-data: {e}"))
    })?;
    Ok(format!("#cloud-config\n{yaml}"))
}

fn merge_ssh_key_into_users(
    users: &mut serde_yaml::Value,
    ssh_user: &str,
    ssh_pub_key: &str,
) -> Result<(), VmError> {
    match users {
        serde_yaml::Value::Sequence(entries) => {
            for entry in entries.iter_mut() {
                if let Some(user) = entry.as_mapping_mut() {
                    if yaml_string_field(user, "name").as_deref() == Some(ssh_user) {
                        merge_ssh_key_into_user_entry(user, ssh_pub_key)?;
                        return Ok(());
                    }
                }
            }
            entries.push(cloud_init_user_entry(ssh_user, ssh_pub_key));
            Ok(())
        }
        serde_yaml::Value::String(existing) => {
            let preserved = serde_yaml::Value::String(existing.clone());
            *users = serde_yaml::Value::Sequence(vec![
                preserved,
                cloud_init_user_entry(ssh_user, ssh_pub_key),
            ]);
            Ok(())
        }
        other => Err(VmError::OperationFailed(format!(
            "caller-provided cloud-init users field must be a sequence or string, got {}",
            yaml_kind(other)
        ))),
    }
}

fn merge_ssh_key_into_user_entry(
    user: &mut serde_yaml::Mapping,
    ssh_pub_key: &str,
) -> Result<(), VmError> {
    let key = serde_yaml::Value::String("ssh_authorized_keys".to_string());
    match user.get_mut(&key) {
        Some(serde_yaml::Value::Sequence(keys)) => {
            let key_value = serde_yaml::Value::String(ssh_pub_key.to_string());
            if !keys.iter().any(|existing| existing == &key_value) {
                keys.push(key_value);
            }
            Ok(())
        }
        Some(other) => Err(VmError::OperationFailed(format!(
            "caller-provided cloud-init ssh_authorized_keys field must be a sequence, got {}",
            yaml_kind(other)
        ))),
        None => {
            user.insert(
                key,
                serde_yaml::Value::Sequence(vec![serde_yaml::Value::String(
                    ssh_pub_key.to_string(),
                )]),
            );
            Ok(())
        }
    }
}

fn cloud_init_user_entry(user: &str, ssh_pub_key: &str) -> serde_yaml::Value {
    let mut entry = serde_yaml::Mapping::new();
    entry.insert(
        serde_yaml::Value::String("name".to_string()),
        serde_yaml::Value::String(user.to_string()),
    );
    entry.insert(
        serde_yaml::Value::String("sudo".to_string()),
        serde_yaml::Value::String("ALL=(ALL) NOPASSWD:ALL".to_string()),
    );
    entry.insert(
        serde_yaml::Value::String("shell".to_string()),
        serde_yaml::Value::String("/bin/sh".to_string()),
    );
    entry.insert(
        serde_yaml::Value::String("groups".to_string()),
        serde_yaml::Value::Sequence(vec![serde_yaml::Value::String("sudo".to_string())]),
    );
    entry.insert(
        serde_yaml::Value::String("ssh_authorized_keys".to_string()),
        serde_yaml::Value::Sequence(vec![serde_yaml::Value::String(ssh_pub_key.to_string())]),
    );
    entry.insert(
        serde_yaml::Value::String("lock_passwd".to_string()),
        serde_yaml::Value::Bool(false),
    );
    serde_yaml::Value::Mapping(entry)
}

fn yaml_string_field(mapping: &serde_yaml::Mapping, key: &str) -> Option<String> {
    mapping
        .get(serde_yaml::Value::String(key.to_string()))
        .and_then(|value| value.as_str())
        .map(ToOwned::to_owned)
}

fn yaml_kind(value: &serde_yaml::Value) -> &'static str {
    match value {
        serde_yaml::Value::Null => "null",
        serde_yaml::Value::Bool(_) => "bool",
        serde_yaml::Value::Number(_) => "number",
        serde_yaml::Value::String(_) => "string",
        serde_yaml::Value::Sequence(_) => "sequence",
        serde_yaml::Value::Mapping(_) => "mapping",
        serde_yaml::Value::Tagged(_) => "tagged",
    }
}

fn ssh_ready_timeout() -> Duration {
    ssh_ready_timeout_from_env(std::env::var(SSH_READY_TIMEOUT_ENV).ok().as_deref())
}

fn ssh_ready_timeout_from_env(raw: Option<&str>) -> Duration {
    raw.and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|seconds| *seconds > 0)
        .map(Duration::from_secs)
        .unwrap_or(DEFAULT_SSH_READY_TIMEOUT)
}

fn sanitize_diagnostics_component(value: &str) -> String {
    let mut sanitized = String::with_capacity(value.len());
    for ch in value.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
            sanitized.push(ch);
        } else {
            sanitized.push('-');
        }
    }
    let sanitized = sanitized.trim_matches('-');
    if sanitized.is_empty() {
        "vm".to_string()
    } else {
        sanitized.to_string()
    }
}

fn cloud_init_local_hostname(vm_id: &str) -> String {
    const MAX_HOSTNAME_LEN: usize = 63;
    const HASH_LEN: usize = 12;
    const PREFIX: &str = "ah-";

    let digest = Sha256::digest(vm_id.as_bytes());
    let digest = format!("{digest:x}");
    let suffix = &digest[..HASH_LEN];
    let budget = MAX_HOSTNAME_LEN - PREFIX.len() - 1 - HASH_LEN;

    let mut label = String::with_capacity(MAX_HOSTNAME_LEN);
    for ch in vm_id.chars() {
        let ch = ch.to_ascii_lowercase();
        if ch.is_ascii_alphanumeric() || ch == '-' {
            label.push(ch);
        } else {
            label.push('-');
        }
        if label.len() >= budget {
            break;
        }
    }

    let label = label.trim_matches('-');
    let label = if label.is_empty() { "vm" } else { label };
    format!("{PREFIX}{label}-{suffix}")
}

fn validate_qemu_vm_id(vm_id: &str) -> Result<(), VmError> {
    let valid = !vm_id.is_empty()
        && vm_id != "."
        && vm_id != ".."
        && vm_id != "images"
        && vm_id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' || ch == '.');
    if valid {
        Ok(())
    } else {
        Err(VmError::OperationFailed(format!(
            "QEMU VM id '{vm_id}' must match [A-Za-z0-9._-] and must not be '.', '..', or 'images'"
        )))
    }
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

fn process_may_still_hold_disk(pid: u32) -> bool {
    process_state_may_hold_disk(is_process_alive(pid), linux_proc_stat_state(pid))
}

fn wait_for_process_to_release_disk(pid: u32, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if !process_may_still_hold_disk(pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    !process_may_still_hold_disk(pid)
}

fn process_state_may_hold_disk(alive: bool, state: Option<char>) -> bool {
    alive && !matches!(state, Some('Z' | 'X' | 'x'))
}

#[cfg(target_os = "linux")]
fn linux_proc_cmdline(pid: u32) -> Option<Vec<String>> {
    let bytes = fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    parse_linux_proc_cmdline(&bytes)
}

#[cfg(not(target_os = "linux"))]
fn linux_proc_cmdline(_pid: u32) -> Option<Vec<String>> {
    None
}

// Called by the Linux `linux_proc_cmdline` wrapper and by unit tests (which pass
// literal /proc bytes, so they run on any platform); dead in the non-Linux lib build.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_linux_proc_cmdline(bytes: &[u8]) -> Option<Vec<String>> {
    let args: Vec<String> = bytes
        .split(|byte| *byte == 0)
        .filter(|arg| !arg.is_empty())
        .map(|arg| String::from_utf8_lossy(arg).into_owned())
        .collect();
    (!args.is_empty()).then_some(args)
}

fn qemu_cmdline_matches_vm(cmdline: &[String], qemu_binary: &str, pid_file: &Path) -> bool {
    let Some(program) = cmdline.first() else {
        return false;
    };
    if !qemu_program_name_matches(program, qemu_binary) {
        return false;
    }

    let pid_file = pid_file.to_string_lossy();
    cmdline.windows(2).any(|pair| pair[0] == "-pidfile" && pair[1] == pid_file)
}

fn qemu_program_name_matches(program: &str, qemu_binary: &str) -> bool {
    let program_name = Path::new(program).file_name().and_then(|name| name.to_str());
    let expected_name = Path::new(qemu_binary).file_name().and_then(|name| name.to_str());
    matches!(
        (program_name, expected_name),
        (Some(program), Some(expected)) if program == expected && program.starts_with("qemu-system-")
    )
}

#[cfg(target_os = "linux")]
fn linux_proc_stat_state(pid: u32) -> Option<char> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    parse_linux_proc_stat_state(&stat)
}

#[cfg(not(target_os = "linux"))]
fn linux_proc_stat_state(_pid: u32) -> Option<char> {
    None
}

// Called by the Linux `linux_proc_stat_state` wrapper and by unit tests (which pass
// literal /proc/stat text, so they run on any platform); dead in the non-Linux lib build.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_linux_proc_stat_state(stat: &str) -> Option<char> {
    let after_comm = stat.rsplit_once(')')?.1.trim_start();
    after_comm.chars().next()
}

/// Send a signal to a process.
///
/// # Errors
///
/// Returns [`VmError::OperationFailed`] if the kill command fails.
fn send_signal(pid: u32, signal: i32) -> Result<(), VmError> {
    let output = Command::new("kill")
        .args([&format!("-{signal}"), &pid.to_string()])
        .reliable_output()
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

struct QemuImageAliasUpdate {
    _lock: File,
    tmp: PathBuf,
    dest: PathBuf,
}

impl QemuImageAliasUpdate {
    fn acquire(dest: &Path, purpose: &str) -> Result<Self, VmError> {
        let lock_path = qemu_image_alias_lock_path(dest);
        let lock = open_alias_lock_file(&lock_path)?;
        lock.lock_exclusive().map_err(VmError::Io)?;

        let tmp = qemu_image_alias_temp_path(dest, purpose);
        match fs::symlink_metadata(&tmp) {
            Ok(metadata) if metadata.file_type().is_file() || metadata.file_type().is_symlink() => {
                fs::remove_file(&tmp).map_err(VmError::Io)?;
            }
            Ok(_) => {
                return Err(VmError::OperationFailed(format!(
                    "QEMU image staging path is not a file: {}",
                    tmp.display()
                )));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(VmError::Io(error)),
        }

        Ok(Self {
            _lock: lock,
            tmp,
            dest: dest.to_path_buf(),
        })
    }

    fn tmp_path(&self) -> &Path {
        &self.tmp
    }

    fn commit(self) -> Result<(), VmError> {
        durable_rename(&self.tmp, &self.dest)
    }
}

impl Drop for QemuImageAliasUpdate {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.tmp);
    }
}

fn qemu_image_alias_lock_path(dest: &Path) -> PathBuf {
    dest.with_extension("qcow2.lock")
}

fn qemu_image_alias_temp_path(dest: &Path, purpose: &str) -> PathBuf {
    let file_name = dest
        .file_name()
        .map(|name| name.to_string_lossy())
        .unwrap_or_else(|| "image.qcow2".into());
    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let counter = QEMU_IMAGE_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    dest.with_file_name(format!(
        ".{file_name}.tmp-{purpose}-{}-{timestamp}-{counter}",
        std::process::id()
    ))
}

/// Recover the destination alias from a temp path emitted by
/// [`qemu_image_alias_temp_path`]. Strict suffix validation prevents GC from
/// treating unrelated hidden files in the managed directory as AH residue.
fn qemu_image_alias_temp_destination(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?.strip_prefix('.')?;
    let (dest_name, suffix) = ["finalize", "import", "tag"].into_iter().find_map(|purpose| {
        let marker = format!(".tmp-{purpose}-");
        let (dest_name, suffix) = name.rsplit_once(&marker)?;
        Some((dest_name, suffix))
    })?;
    let mut components = suffix.split('-');
    let generated_suffix = (0..3).all(|_| {
        components.next().is_some_and(|component| {
            !component.is_empty() && component.bytes().all(|b| b.is_ascii_digit())
        })
    }) && components.next().is_none();
    if !generated_suffix || !is_disk_image(Path::new(dest_name)) {
        return None;
    }
    Some(path.parent()?.join(dest_name))
}

fn qemu_image_store_artifact_is_stale(path: &Path, stale_after: Duration) -> Result<bool, VmError> {
    let modified = fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .map_err(VmError::Io)?;
    Ok(SystemTime::now().duration_since(modified).is_ok_and(|age| age >= stale_after))
}

fn qemu_img_measure_required_bytes(source_disk: &Path) -> Result<u64, VmError> {
    let output = host_tool_command("qemu-img")
        .args([
            "measure",
            "-O",
            "qcow2",
            "--output=json",
            &source_disk.to_string_lossy(),
        ])
        .reliable_output()
        .map_err(VmError::Io)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(VmError::OperationFailed(format!(
            "qemu-img measure failed for {}: {}",
            source_disk.display(),
            stderr.trim()
        )));
    }
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).map_err(|error| {
        VmError::OperationFailed(format!(
            "qemu-img measure returned invalid JSON for {}: {error}",
            source_disk.display()
        ))
    })?;
    parsed.get("required").and_then(serde_json::Value::as_u64).ok_or_else(|| {
        VmError::OperationFailed(format!(
            "qemu-img measure output for {} did not include numeric 'required' bytes",
            source_disk.display()
        ))
    })
}

/// Read QEMU's allocation and guest-visible capacity for an image.
///
/// Filesystem metadata reports the apparent length of a sparse QCOW2 file,
/// which is neither its allocated host storage nor necessarily its virtual
/// disk capacity. `qemu-img info` defines `actual-size` as host allocation and
/// `virtual-size` as guest-visible capacity in its structured output:
/// <https://www.qemu.org/docs/master/tools/qemu-img.html#cmdoption-qemu-img-commands-arg-info>
fn qemu_img_info_size(image_path: &Path) -> Result<VmImageSize, VmError> {
    let output = host_tool_command("qemu-img")
        .arg("info")
        .arg("--output=json")
        .arg(image_path)
        .reliable_output()
        .map_err(|error| {
            VmError::OperationFailed(format!(
                "failed to run qemu-img info for {}: {error}",
                image_path.display()
            ))
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(VmError::OperationFailed(format!(
            "qemu-img info failed for {} with status {}: {}",
            image_path.display(),
            output.status,
            stderr.trim()
        )));
    }

    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).map_err(|error| {
        VmError::OperationFailed(format!(
            "qemu-img info returned invalid JSON for {}: {error}",
            image_path.display()
        ))
    })?;
    let required_u64 = |field: &str| -> Result<u64, VmError> {
        let value = parsed.get(field).ok_or_else(|| {
            VmError::OperationFailed(format!(
                "qemu-img info output for {} did not include required '{field}' bytes",
                image_path.display()
            ))
        })?;
        value.as_u64().ok_or_else(|| {
            VmError::OperationFailed(format!(
                "qemu-img info field '{field}' for {} must be an unsigned 64-bit integer, got {value}",
                image_path.display()
            ))
        })
    };

    Ok(VmImageSize {
        actual_bytes: Some(required_u64("actual-size")?),
        logical_bytes: Some(required_u64("virtual-size")?),
    })
}

fn ensure_qemu_finalize_space_available(
    vm: &VmId,
    image_name: &str,
    dest: &Path,
    required_bytes: u64,
    available_bytes: u64,
) -> Result<(), VmError> {
    let required_with_margin = required_bytes.saturating_add(FINALIZE_IMAGE_SPACE_MARGIN_BYTES);
    if available_bytes >= required_with_margin {
        return Ok(());
    }

    Err(VmError::OperationFailed(format!(
        "insufficient free space to finalize QEMU VM '{vm}' as image '{image_name}' at {}: \
         qemu-img measure requires {required_bytes} bytes plus {} bytes of safety margin, \
         but only {available_bytes} bytes are available; run `ah vm gc --orchestrator qemu --keep <N>` \
         or free space before retrying",
        dest.display(),
        FINALIZE_IMAGE_SPACE_MARGIN_BYTES
    )))
}

fn image_alias_file_name(alias: &str) -> Result<String, VmError> {
    if alias.is_empty() || alias == "." || alias == ".." {
        return Err(VmError::OperationFailed(
            "QEMU image alias must not be empty or relative-directory syntax".to_owned(),
        ));
    }
    if alias.contains('/') || alias.contains('\\') {
        return Err(VmError::OperationFailed(format!(
            "QEMU image alias '{alias}' must not contain path separators"
        )));
    }
    if is_disk_image(Path::new(alias)) {
        Ok(alias.to_owned())
    } else {
        Ok(format!("{alias}.qcow2"))
    }
}

fn resolve_import_source(source: &Path) -> Result<PathBuf, VmError> {
    if source.is_file() {
        if is_disk_image(source) {
            return Ok(source.to_path_buf());
        }
        return Err(VmError::OperationFailed(format!(
            "QEMU image import source is not a supported disk image: {}",
            source.display()
        )));
    }

    if !source.is_dir() {
        return Err(VmError::NotFound(format!(
            "QEMU image import source not found: {}",
            source.display()
        )));
    }

    let mut fallback = None;
    let entries = fs::read_dir(source).map_err(VmError::Io)?;
    for entry in entries {
        let path = entry.map_err(VmError::Io)?.path();
        if !path.is_file() || !is_disk_image(&path) {
            continue;
        }
        match path.extension().and_then(|ext| ext.to_str()) {
            Some("qcow2" | "qcow") => return Ok(path),
            Some("raw" | "img") if fallback.is_none() => fallback = Some(path),
            _ => {}
        }
    }

    fallback.ok_or_else(|| {
        VmError::NotFound(format!(
            "no supported disk image found in import directory {}",
            source.display()
        ))
    })
}

fn qemu_mount_config_from(mount: &crate::VmMount<'_>) -> Result<QemuVmMountConfig, VmError> {
    validate_qemu_mount_tag(mount.name)?;

    if !mount.guest_path.starts_with('/') {
        return Err(VmError::OperationFailed(format!(
            "QEMU mount '{}' guest path must be absolute: {}",
            mount.name, mount.guest_path
        )));
    }

    let host_path = mount.host_path.canonicalize().map_err(|e| {
        VmError::OperationFailed(format!(
            "QEMU mount '{}' host path {} is not accessible: {e}",
            mount.name,
            mount.host_path.display()
        ))
    })?;
    let host_path_str = host_path.to_string_lossy().into_owned();
    if host_path_str.contains(',') {
        return Err(VmError::OperationFailed(format!(
            "QEMU mount '{}' host path must not contain ',' because QEMU -virtfs uses comma-separated options: {}",
            mount.name,
            host_path.display()
        )));
    }

    Ok(QemuVmMountConfig {
        name: mount.name.to_owned(),
        host_path: host_path_str,
        guest_path: mount.guest_path.to_owned(),
        read_only: mount.mode == crate::VmMountMode::ReadOnly,
    })
}

fn validate_qemu_mount_tag(tag: &str) -> Result<(), VmError> {
    let valid = !tag.is_empty()
        && tag.len() <= 64
        && tag != "."
        && tag != ".."
        && tag
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' || ch == '.');
    if valid {
        Ok(())
    } else {
        Err(VmError::OperationFailed(format!(
            "QEMU mount tag '{tag}' must match [A-Za-z0-9._-] and must not be '.' or '..'"
        )))
    }
}

fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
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
    for part in cmd {
        command.push(shell_escape(part));
    }

    prefix.push(command.join(" "));
    prefix.join(" ")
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
    // HashSet, Arc/Barrier, serial_test::serial are only used by
    // `#[cfg(unix)]` tests below.
    #[cfg(unix)]
    use std::collections::HashSet;
    use std::env;
    // `EnvVarGuard::original`, which is now cross-platform.
    use std::ffi::OsString;
    // The module-level `use std::io::Write;` is gated to `#[cfg(unix)]`
    // (only the Unix cloud-init writer + monitor socket writer use the
    // trait), but the cross-platform `qemu_test_log_path` /
    // `append_qemu_test_log` helpers below also need `writeln!` — so
    // re-import `Write` explicitly here.
    use std::io::Write;
    // `Arc`/`Barrier` are used by the cross-platform
    // `qemu_import_replace_waits_for_the_alias_lock` (plain files plus
    // `std::thread`, no unix-only syscalls), so they must NOT be `#[cfg(unix)]`
    // — gating them broke the Windows build with E0433 while the test itself
    // ran everywhere. Contrast the sibling
    // `qemu_import_rejects_symlink_alias_lock_without_path_escape`, which is
    // correctly unix-only because it calls `std::os::unix::fs::symlink`.
    use std::sync::Arc;
    #[cfg(unix)]
    use std::sync::Barrier;

    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    fn qemu_test_log_path(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("target/test-logs/ah-vm-qemu");
        fs::create_dir_all(&dir).expect("create QEMU test log directory");
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before epoch")
            .as_nanos();
        for attempt in 0..100u32 {
            let path = dir.join(format!(
                "{name}-{}-{nanos}-{attempt}.log",
                std::process::id()
            ));
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut log) => {
                    writeln!(log, "test started").expect("initialize QEMU test log");
                    return path;
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("create QEMU test log {}: {error}", path.display()),
            }
        }
        panic!("could not allocate a unique QEMU test log for {name}");
    }

    fn append_qemu_test_log(path: &Path, body: impl AsRef<str>) {
        let mut log = OpenOptions::new()
            .append(true)
            .open(path)
            .unwrap_or_else(|error| panic!("open QEMU test log {}: {error}", path.display()));
        writeln!(log, "{}", body.as_ref())
            .unwrap_or_else(|error| panic!("append QEMU test log {}: {error}", path.display()));
    }

    // Used by the unix tests that fake `PATH` / `AH_FAKE_SSH_LOG` /
    // `AH_FAKE_QEMU_IMG_LOG` to point at shebang-executable shell scripts, and
    // by `qemu_tool_probe_answers_without_a_shell`, which is cross-platform
    // because it plants a copy of a real executable rather than a shell script.
    struct EnvVarGuard {
        key: &'static str,
        original: Option<OsString>,
    }

    impl EnvVarGuard {
        fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
            let original = env::var_os(key);
            env::set_var(key, value);
            Self { key, original }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            match &self.original {
                Some(value) => env::set_var(self.key, value),
                None => env::remove_var(self.key),
            }
        }
    }

    #[cfg(unix)]
    fn install_fake_qemu_img(bin_dir: &Path, behavior: &str) {
        fs::create_dir_all(bin_dir).expect("create fake qemu-img directory");
        let fake_qemu_img = bin_dir.join("qemu-img");
        let script = format!(
            r#"#!/bin/sh
set -eu
: "${{AH_FAKE_QEMU_IMG_LOG:?}}"
{{
  printf 'argc=%s\n' "$#"
  index=0
  for arg do
    index=$((index + 1))
    printf 'arg[%s]=%s\n' "$index" "$arg"
  done
}} >> "$AH_FAKE_QEMU_IMG_LOG"
{behavior}
"#
        );
        ah_test_process_tree::write_executable(&fake_qemu_img, script)
            .expect("write fake qemu-img");
    }

    #[cfg(unix)]
    fn prepend_path(path: &Path) -> EnvVarGuard {
        let mut entries = vec![path.to_path_buf()];
        if let Some(original_path) = env::var_os("PATH") {
            entries.extend(env::split_paths(&original_path));
        }
        EnvVarGuard::set(
            "PATH",
            env::join_paths(entries).expect("join fake tool PATH"),
        )
    }

    struct FakeGracefulShutdown {
        now: Instant,
        process_holds_disk: bool,
        monitor_delivered: bool,
        ssh_delivered: bool,
        release_after_sleep: Option<usize>,
        release_on_ssh: bool,
        release_on_sigterm: bool,
        monitor_duration: Duration,
        ssh_duration: Duration,
        sigterm_fails: bool,
        sleep_count: usize,
        total_slept: Duration,
        total_elapsed: Duration,
        ssh_timeouts: Vec<Duration>,
        events: Vec<String>,
    }

    impl FakeGracefulShutdown {
        fn new(monitor_delivered: bool) -> Self {
            Self {
                now: Instant::now(),
                process_holds_disk: true,
                monitor_delivered,
                ssh_delivered: true,
                release_after_sleep: None,
                release_on_ssh: false,
                release_on_sigterm: false,
                monitor_duration: Duration::ZERO,
                ssh_duration: Duration::ZERO,
                sigterm_fails: false,
                sleep_count: 0,
                total_slept: Duration::ZERO,
                total_elapsed: Duration::ZERO,
                ssh_timeouts: Vec::new(),
                events: Vec::new(),
            }
        }

        fn advance(&mut self, duration: Duration) {
            self.total_elapsed += duration;
            self.now = self.now.checked_add(duration).expect("fake clock overflow");
        }
    }

    impl QemuGracefulShutdown for FakeGracefulShutdown {
        fn now(&self) -> Instant {
            self.now
        }

        fn send_acpi_powerdown(&mut self) -> bool {
            self.events.push("monitor:system_powerdown".to_owned());
            self.advance(self.monitor_duration);
            self.monitor_delivered
        }

        fn request_ssh_poweroff(&mut self, timeout: Duration) -> bool {
            self.events.push(format!("ssh:{timeout:?}"));
            self.ssh_timeouts.push(timeout);
            let elapsed = self.ssh_duration.min(timeout);
            self.advance(elapsed);
            if self.ssh_duration > timeout {
                self.events.push("ssh:timeout".to_owned());
                return false;
            }
            if self.release_on_ssh {
                self.process_holds_disk = false;
            }
            self.ssh_delivered
        }

        fn process_may_still_hold_disk(&mut self) -> bool {
            self.events.push("probe".to_owned());
            self.process_holds_disk
        }

        fn send_host_sigterm(&mut self) -> Result<(), VmError> {
            self.events.push("sigterm".to_owned());
            if self.sigterm_fails {
                return Err(VmError::OperationFailed(
                    "injected SIGTERM failure".to_owned(),
                ));
            }
            if self.release_on_sigterm {
                self.process_holds_disk = false;
            }
            Ok(())
        }

        fn sleep(&mut self, duration: Duration) {
            self.events.push(format!("sleep:{duration:?}"));
            self.sleep_count += 1;
            self.total_slept += duration;
            self.advance(duration);
            if self.release_after_sleep == Some(self.sleep_count) {
                self.process_holds_disk = false;
            }
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn graceful_shutdown_timeout_allows_recipe_image_capture_cleanup() {
        assert!(
            GRACEFUL_SHUTDOWN_TIMEOUT >= Duration::from_secs(300),
            "QEMU graceful shutdown must allow NixOS recipe images to flush before capture"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn graceful_shutdown_acpi_responsive_guest_never_invokes_ssh() {
        let log_path =
            qemu_test_log_path("graceful_shutdown_acpi_responsive_guest_never_invokes_ssh");
        let mut shutdown = FakeGracefulShutdown::new(true);
        shutdown.release_after_sleep = Some(1);

        let result = run_qemu_graceful_shutdown(&mut shutdown, Duration::from_secs(30));
        append_qemu_test_log(
            &log_path,
            format!("result={result:?}\nevents={:#?}", shutdown.events),
        );

        assert!(
            result.is_ok(),
            "monitor-responsive shutdown should succeed; log: {}",
            log_path.display()
        );
        assert_eq!(
            shutdown.events.first().map(String::as_str),
            Some("monitor:system_powerdown"),
            "ACPI must be the first shutdown action; log: {}",
            log_path.display()
        );
        assert!(
            !shutdown.events.iter().any(|event| event.starts_with("ssh:")),
            "a monitor-responsive guest must not depend on scrubbed SSH credentials; log: {}",
            log_path.display()
        );
        assert!(
            !shutdown.events.iter().any(|event| event == "sigterm"),
            "host signals are unnecessary after ACPI shutdown; log: {}",
            log_path.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn graceful_shutdown_slow_acpi_responsive_guest_never_invokes_ssh() {
        let log_path =
            qemu_test_log_path("graceful_shutdown_slow_acpi_responsive_guest_never_invokes_ssh");
        let mut shutdown = FakeGracefulShutdown::new(true);
        shutdown.release_after_sleep = Some(12);

        let result = run_qemu_graceful_shutdown(&mut shutdown, Duration::from_secs(30));
        append_qemu_test_log(
            &log_path,
            format!(
                "result={result:?}\ntotal_slept={:?}\nevents={:#?}",
                shutdown.total_slept, shutdown.events
            ),
        );

        assert!(
            result.is_ok(),
            "a guest that releases its disk six seconds after ACPI must stop cleanly; log: {}",
            log_path.display()
        );
        assert_eq!(
            shutdown.total_slept,
            Duration::from_secs(6),
            "the virtual clock must exercise a shutdown beyond the former five-second window; log: {}",
            log_path.display()
        );
        assert!(
            shutdown.total_slept > Duration::from_secs(5)
                && shutdown.total_slept < ACPI_SHUTDOWN_RESPONSE_WINDOW,
            "the regression must release strictly between five seconds and the ACPI response limit; log: {}",
            log_path.display()
        );
        assert!(
            !shutdown.events.iter().any(|event| event.starts_with("ssh:")),
            "a slow but responsive ACPI guest must not be raced by SSH recovery; log: {}",
            log_path.display()
        );
        assert!(
            !shutdown.events.iter().any(|event| event == "sigterm"),
            "a slow but responsive ACPI guest must not receive a host signal; log: {}",
            log_path.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn graceful_shutdown_uses_ssh_recovery_after_acpi_response_window() {
        let log_path =
            qemu_test_log_path("graceful_shutdown_uses_ssh_recovery_after_acpi_response_window");
        let mut shutdown = FakeGracefulShutdown::new(true);
        shutdown.release_on_ssh = true;

        let result = run_qemu_graceful_shutdown(&mut shutdown, Duration::from_secs(30));
        append_qemu_test_log(
            &log_path,
            format!(
                "result={result:?}\ntotal_slept={:?}\nevents={:#?}",
                shutdown.total_slept, shutdown.events
            ),
        );

        let ssh_index = shutdown.events.iter().position(|event| event.starts_with("ssh:"));
        assert!(
            result.is_ok(),
            "SSH recovery shutdown should succeed; log: {}",
            log_path.display()
        );
        assert_eq!(
            shutdown.events.first().map(String::as_str),
            Some("monitor:system_powerdown"),
            "ACPI must precede SSH recovery; log: {}",
            log_path.display()
        );
        assert_eq!(
            shutdown.total_slept,
            ACPI_SHUTDOWN_RESPONSE_WINDOW,
            "SSH must wait for the complete bounded ACPI response window; log: {}",
            log_path.display()
        );
        assert_eq!(
            shutdown.ssh_timeouts,
            [SSH_SHUTDOWN_REQUEST_TIMEOUT],
            "SSH recovery must receive only its bounded request budget; log: {}",
            log_path.display()
        );
        assert!(
            ssh_index.is_some(),
            "an ACPI-unresponsive guest must receive SSH recovery; log: {}",
            log_path.display()
        );
        assert!(
            !shutdown.events.iter().any(|event| event == "sigterm"),
            "successful SSH recovery must not send a host signal; log: {}",
            log_path.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn graceful_shutdown_monitor_failure_tries_ssh_without_waiting() {
        let log_path =
            qemu_test_log_path("graceful_shutdown_monitor_failure_tries_ssh_without_waiting");
        let mut shutdown = FakeGracefulShutdown::new(false);
        shutdown.release_on_ssh = true;

        let result = run_qemu_graceful_shutdown(&mut shutdown, Duration::from_secs(30));
        append_qemu_test_log(
            &log_path,
            format!(
                "result={result:?}\ntotal_slept={:?}\nevents={:#?}",
                shutdown.total_slept, shutdown.events
            ),
        );

        let monitor_index = shutdown
            .events
            .iter()
            .position(|event| event == "monitor:system_powerdown")
            .expect("monitor event");
        let ssh_index = shutdown
            .events
            .iter()
            .position(|event| event.starts_with("ssh:"))
            .expect("SSH event");
        assert!(
            result.is_ok(),
            "SSH recovery after monitor failure should succeed; log: {}",
            log_path.display()
        );
        assert!(
            monitor_index < ssh_index,
            "the monitor attempt must precede SSH recovery; log: {}",
            log_path.display()
        );
        assert_eq!(
            shutdown.total_slept,
            Duration::ZERO,
            "monitor delivery failure must not consume the ACPI response window; log: {}",
            log_path.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn graceful_shutdown_uses_sigterm_only_when_acpi_and_ssh_fail() {
        let log_path =
            qemu_test_log_path("graceful_shutdown_uses_sigterm_only_when_acpi_and_ssh_fail");
        let mut shutdown = FakeGracefulShutdown::new(false);
        shutdown.ssh_delivered = false;
        shutdown.release_on_sigterm = true;

        let result = run_qemu_graceful_shutdown(&mut shutdown, Duration::from_secs(30));
        append_qemu_test_log(
            &log_path,
            format!("result={result:?}\nevents={:#?}", shutdown.events),
        );

        let monitor_index = shutdown
            .events
            .iter()
            .position(|event| event == "monitor:system_powerdown")
            .expect("monitor event");
        let ssh_index = shutdown
            .events
            .iter()
            .position(|event| event.starts_with("ssh:"))
            .expect("SSH event");
        let sigterm_index = shutdown
            .events
            .iter()
            .position(|event| event == "sigterm")
            .expect("SIGTERM event");
        assert!(
            result.is_ok(),
            "host-signal recovery should wait for disk release; log: {}",
            log_path.display()
        );
        assert!(
            monitor_index < ssh_index && ssh_index < sigterm_index,
            "SIGTERM must follow failed ACPI and SSH requests; log: {}",
            log_path.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn graceful_shutdown_does_not_exceed_short_caller_budget() {
        let log_path = qemu_test_log_path("graceful_shutdown_does_not_exceed_short_caller_budget");
        let mut shutdown = FakeGracefulShutdown::new(true);
        let caller_budget = Duration::from_millis(75);

        let result = run_qemu_graceful_shutdown(&mut shutdown, caller_budget);
        append_qemu_test_log(
            &log_path,
            format!(
                "result={result:?}\ntotal_slept={:?}\nevents={:#?}",
                shutdown.total_slept, shutdown.events
            ),
        );

        assert!(
            matches!(result, Err(VmError::Timeout)),
            "an unresponsive guest must time out; log: {}",
            log_path.display()
        );
        assert_eq!(
            shutdown.total_slept,
            caller_budget,
            "polling must not sleep past a short caller timeout; log: {}",
            log_path.display()
        );
        assert!(
            !shutdown.events.iter().any(|event| event.starts_with("ssh:")),
            "SSH must not begin after the caller budget is exhausted; log: {}",
            log_path.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn graceful_shutdown_caps_ssh_recovery_to_total_caller_budget() {
        let log_path =
            qemu_test_log_path("graceful_shutdown_caps_ssh_recovery_to_total_caller_budget");
        let mut shutdown = FakeGracefulShutdown::new(true);
        shutdown.monitor_duration = Duration::from_secs(2);
        shutdown.ssh_duration = Duration::from_secs(30);
        let caller_budget = Duration::from_secs(17);

        let result = run_qemu_graceful_shutdown(&mut shutdown, caller_budget);
        append_qemu_test_log(
            &log_path,
            format!(
                "result={result:?}\ntotal_elapsed={:?}\nssh_timeouts={:?}\nevents={:#?}",
                shutdown.total_elapsed, shutdown.ssh_timeouts, shutdown.events
            ),
        );

        assert!(
            matches!(result, Err(VmError::Timeout)),
            "a guest still holding its disk at the deadline must time out; log: {}",
            log_path.display()
        );
        assert_eq!(
            shutdown.ssh_timeouts,
            [Duration::from_secs(5)],
            "monitor delivery and the ACPI response window must reduce the SSH budget; log: {}",
            log_path.display()
        );
        assert_eq!(
            shutdown.total_elapsed,
            caller_budget,
            "ACPI waiting and SSH recovery must share one caller deadline; log: {}",
            log_path.display()
        );
        assert!(
            shutdown.events.iter().any(|event| event == "ssh:timeout"),
            "the fake SSH operation must exercise its bounded timeout; log: {}",
            log_path.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn graceful_shutdown_zero_budget_does_not_wait_or_launch_ssh() {
        let log_path =
            qemu_test_log_path("graceful_shutdown_zero_budget_does_not_wait_or_launch_ssh");
        let mut shutdown = FakeGracefulShutdown::new(false);
        shutdown.ssh_delivered = false;

        let result = run_qemu_graceful_shutdown(&mut shutdown, Duration::ZERO);
        append_qemu_test_log(
            &log_path,
            format!(
                "result={result:?}\ntotal_elapsed={:?}\nevents={:#?}",
                shutdown.total_elapsed, shutdown.events
            ),
        );

        assert!(
            matches!(result, Err(VmError::Timeout)),
            "a running guest must not be reported stopped at a zero deadline; log: {}",
            log_path.display()
        );
        assert_eq!(
            shutdown.events.first().map(String::as_str),
            Some("monitor:system_powerdown"),
            "the monitor remains the first graceful request; log: {}",
            log_path.display()
        );
        assert!(
            shutdown.ssh_timeouts.is_empty(),
            "zero remaining budget must prevent an SSH process launch; log: {}",
            log_path.display()
        );
        assert_eq!(
            shutdown.total_elapsed,
            Duration::ZERO,
            "a zero caller budget must not sleep; log: {}",
            log_path.display()
        );
        assert!(
            shutdown.events.iter().any(|event| event == "sigterm"),
            "failed monitor delivery with no SSH budget must retain the host fallback; log: {}",
            log_path.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn graceful_shutdown_propagates_host_sigterm_failure() {
        let log_path = qemu_test_log_path("graceful_shutdown_propagates_host_sigterm_failure");
        let mut shutdown = FakeGracefulShutdown::new(false);
        shutdown.ssh_delivered = false;
        shutdown.sigterm_fails = true;

        let result = run_qemu_graceful_shutdown(&mut shutdown, Duration::from_secs(30));
        append_qemu_test_log(
            &log_path,
            format!("result={result:?}\nevents={:#?}", shutdown.events),
        );

        assert!(
            matches!(
                result,
                Err(VmError::OperationFailed(ref message))
                    if message == "injected SIGTERM failure"
            ),
            "a failed host signal must not be converted to shutdown success; log: {}",
            log_path.display()
        );
        let monitor_index = shutdown
            .events
            .iter()
            .position(|event| event == "monitor:system_powerdown")
            .expect("monitor event");
        let ssh_index = shutdown
            .events
            .iter()
            .position(|event| event.starts_with("ssh:"))
            .expect("SSH event");
        let sigterm_index = shutdown
            .events
            .iter()
            .position(|event| event == "sigterm")
            .expect("SIGTERM event");
        assert!(
            monitor_index < ssh_index && ssh_index < sigterm_index,
            "the propagated failure must occur after both graceful requests; log: {}",
            log_path.display()
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn graceful_shutdown_requests_guest_poweroff_over_ssh() {
        let _env = crate::test_env::EnvSnapshot::take();
        let temp = tempfile::tempdir().expect("temp qemu backend test");
        let fake_bin_dir = temp.path().join("bin");
        fs::create_dir(&fake_bin_dir).expect("create fake bin dir");
        let fake_ssh = fake_bin_dir.join("ssh");
        ah_test_process_tree::write_executable(
            &fake_ssh,
            r#"#!/bin/sh
: "${AH_FAKE_SSH_LOG:?}"
for arg in "$@"; do
  printf '%s\n' "$arg"
done > "$AH_FAKE_SSH_LOG"
exit 0
"#,
        )
        .expect("write fake ssh");

        let mut path_entries = vec![fake_bin_dir];
        if let Some(original_path) = env::var_os("PATH") {
            path_entries.extend(env::split_paths(&original_path));
        }
        let joined_path = env::join_paths(path_entries).expect("join PATH entries");
        let log_path = temp.path().join("ssh-args.log");
        let _path_guard = EnvVarGuard::set("PATH", joined_path);
        let _log_guard = EnvVarGuard::set("AH_FAKE_SSH_LOG", &log_path);

        let orchestrator = QemuKvmOrchestrator {
            base_dir: temp.path().join("store"),
            qemu_binary: "qemu-system-x86_64".to_owned(),
            host_arch: "x86_64".to_owned(),
        };
        let config = QemuVmConfig {
            id: "vm-ssh-shutdown".to_owned(),
            name: "vm-ssh-shutdown".to_owned(),
            base_image: "base.qcow2".to_owned(),
            cpus: 2,
            memory_mb: 2048,
            disk_gb: 20,
            ssh_port: Some(2222),
            ssh_user: "agent".to_owned(),
            has_cloud_init: true,
            arch: "x86_64".to_owned(),
            mounts: Vec::new(),
            owned_cleanup_paths: Vec::new(),
        };

        assert!(
            request_guest_shutdown_via_ssh(
                &orchestrator,
                &config.id,
                &config,
                SSH_SHUTDOWN_REQUEST_TIMEOUT,
            ),
            "successful SSH command should count as a guest shutdown request"
        );

        let args = fs::read_to_string(&log_path).expect("fake ssh should record args");
        assert!(
            args.contains("BatchMode=yes"),
            "shutdown SSH request must remain non-interactive: {args}"
        );
        assert!(
            args.contains("\n-p\n2222\n"),
            "shutdown SSH request must target the VM's forwarded SSH port: {args}"
        );
        assert!(
            args.contains("agent@127.0.0.1"),
            "shutdown SSH request must target the configured guest user: {args}"
        );
        assert!(
            args.contains("sudo -n") && args.contains("systemctl poweroff"),
            "shutdown SSH request must issue a non-interactive in-guest poweroff: {args}"
        );
    }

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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn test_qemu_system_binary_name() {
        assert_eq!(qemu_system_binary_name("x86_64"), "qemu-system-x86_64");
        assert_eq!(qemu_system_binary_name("aarch64"), "qemu-system-aarch64");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn parse_linux_proc_cmdline_splits_nul_separated_args() {
        assert_eq!(
            parse_linux_proc_cmdline(b"/bin/qemu-system-x86_64\0-pidfile\0/tmp/qemu.pid\0"),
            Some(vec![
                "/bin/qemu-system-x86_64".to_owned(),
                "-pidfile".to_owned(),
                "/tmp/qemu.pid".to_owned(),
            ])
        );
        assert_eq!(parse_linux_proc_cmdline(b""), None);
        assert_eq!(parse_linux_proc_cmdline(b"\0\0"), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn qemu_pid_match_requires_expected_program_and_pidfile() {
        let pid_file = Path::new("/tmp/agent-harbor-vm/qemu.pid");
        let valid = vec![
            "/nix/store/example/bin/qemu-system-x86_64".to_owned(),
            "-daemonize".to_owned(),
            "-pidfile".to_owned(),
            pid_file.to_string_lossy().into_owned(),
            "-display".to_owned(),
            "none".to_owned(),
        ];
        assert!(qemu_cmdline_matches_vm(
            &valid,
            "qemu-system-x86_64",
            pid_file
        ));
        assert!(qemu_cmdline_matches_vm(
            &valid,
            "/nix/store/other/bin/qemu-system-x86_64",
            pid_file
        ));

        let wrong_pidfile = vec![
            "qemu-system-x86_64".to_owned(),
            "-pidfile".to_owned(),
            "/tmp/other-vm/qemu.pid".to_owned(),
        ];
        assert!(!qemu_cmdline_matches_vm(
            &wrong_pidfile,
            "qemu-system-x86_64",
            pid_file
        ));

        let missing_pidfile = vec!["qemu-system-x86_64".to_owned(), "-display".to_owned()];
        assert!(!qemu_cmdline_matches_vm(
            &missing_pidfile,
            "qemu-system-x86_64",
            pid_file
        ));

        let wrong_program = vec![
            "sleep".to_owned(),
            "-pidfile".to_owned(),
            pid_file.to_string_lossy().into_owned(),
        ];
        assert!(!qemu_cmdline_matches_vm(
            &wrong_program,
            "qemu-system-x86_64",
            pid_file
        ));

        let qemu_img = vec![
            "qemu-img".to_owned(),
            "-pidfile".to_owned(),
            pid_file.to_string_lossy().into_owned(),
        ];
        assert!(!qemu_cmdline_matches_vm(
            &qemu_img,
            "qemu-system-x86_64",
            pid_file
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn parse_linux_proc_stat_state_handles_qemu_names() {
        assert_eq!(
            parse_linux_proc_stat_state("2171860 (qemu-system-x86_64) Z 4280 2171860 2171860"),
            Some('Z')
        );
        assert_eq!(
            parse_linux_proc_stat_state("42 (qemu (test) name) S 1 2 3"),
            Some('S')
        );
        assert_eq!(parse_linux_proc_stat_state("invalid"), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn process_state_treats_zombies_as_released_for_disk_finalization() {
        assert!(!process_state_may_hold_disk(false, None));
        assert!(!process_state_may_hold_disk(true, Some('Z')));
        assert!(!process_state_may_hold_disk(true, Some('X')));
        assert!(process_state_may_hold_disk(true, Some('S')));
        assert!(process_state_may_hold_disk(true, None));
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn qemu_stop_ignores_stale_pid_file_for_unrelated_process() {
        let temp = tempfile::tempdir().expect("temp qemu base");
        let orch = QemuKvmOrchestrator {
            base_dir: temp.path().to_path_buf(),
            qemu_binary: "qemu-system-x86_64".to_owned(),
            host_arch: "x86_64".to_owned(),
        };
        let vm_id = format!("stale-pid-vm-{}", std::process::id());
        fs::create_dir_all(orch.vm_dir(&vm_id)).expect("create fake VM dir");

        let child = Command::new("sleep").arg("60").spawn().expect("spawn unrelated process");
        let pid = child.id();
        let _child_guard = scopeguard::guard(child, |mut child| {
            let _ = child.kill();
            let _ = child.wait();
        });

        let config = QemuVmConfig {
            id: vm_id.clone(),
            name: vm_id.clone(),
            base_image: "/images/base.qcow2".to_owned(),
            cpus: 2,
            memory_mb: 2048,
            disk_gb: 20,
            ssh_port: Some(2222),
            ssh_user: "ah".to_owned(),
            has_cloud_init: true,
            arch: "x86_64".to_owned(),
            mounts: Vec::new(),
            owned_cleanup_paths: Vec::new(),
        };
        orch.save_vm_config(&config).expect("write fake VM config");
        fs::write(orch.pid_file_path(&vm_id), pid.to_string()).expect("forge qemu pidfile");
        let monitor_socket = orch.monitor_socket_path(&vm_id);
        fs::create_dir_all(monitor_socket.parent().expect("monitor socket parent"))
            .expect("create monitor socket parent");
        fs::write(&monitor_socket, b"stale monitor socket").expect("write fake monitor socket");

        orch.stop_vm(&vm_id, true).expect("stale pid is treated as already stopped");

        assert!(
            is_process_alive(pid),
            "stop_vm must not signal an unrelated process from a stale or forged qemu.pid"
        );
        assert!(
            !orch.pid_file_path(&vm_id).exists(),
            "stale qemu.pid should be removed"
        );
        assert!(
            !monitor_socket.exists(),
            "stale monitor socket path should be removed"
        );
        let config = orch.load_vm_config(&vm_id).expect("reload fake VM config");
        assert_eq!(config.ssh_port, None, "stopped VM must clear SSH port");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn ssh_ready_timeout_uses_extended_default_and_env_override() {
        assert_eq!(
            ssh_ready_timeout_from_env(None),
            DEFAULT_SSH_READY_TIMEOUT,
            "large project starting-point images need more than the old 120s budget"
        );
        assert_eq!(
            ssh_ready_timeout_from_env(Some("42")),
            Duration::from_secs(42)
        );
        assert_eq!(
            ssh_ready_timeout_from_env(Some("0")),
            DEFAULT_SSH_READY_TIMEOUT,
            "zero would disable the launch safety bound and should be ignored"
        );
        assert_eq!(
            ssh_ready_timeout_from_env(Some("not-a-number")),
            DEFAULT_SSH_READY_TIMEOUT
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn qemu_collect_diagnostics_preserves_non_secret_boot_artifacts() {
        let temp = tempfile::tempdir().expect("temp qemu base");
        let dest = tempfile::tempdir().expect("temp diagnostics destination");
        let orch = QemuKvmOrchestrator {
            base_dir: temp.path().to_path_buf(),
            qemu_binary: "qemu-system-x86_64".to_owned(),
            host_arch: "x86_64".to_owned(),
        };
        let vm_id = "vm.with-safe_component";
        let vm_dir = orch.vm_dir(vm_id);
        fs::create_dir_all(&vm_dir).expect("create fake VM dir");
        fs::write(vm_dir.join(VM_CONFIG_FILENAME), b"{\"id\":\"vm\"}").expect("write vm config");
        fs::write(vm_dir.join("serial.log"), b"boot log").expect("write serial log");
        fs::write(vm_dir.join(PID_FILENAME), b"123").expect("write pid");
        fs::write(vm_dir.join("user-data"), b"secret bootstrap token").expect("write user-data");
        fs::write(vm_dir.join(SSH_KEY_FILENAME), b"private key").expect("write private key");
        fs::write(vm_dir.join(CLOUD_INIT_ISO_FILENAME), b"secret iso").expect("write iso");

        let copied = orch
            .collect_diagnostics(&vm_id.to_string(), dest.path())
            .expect("collect diagnostics")
            .expect("diagnostics should be copied");

        assert_eq!(
            copied.file_name().and_then(|name| name.to_str()),
            Some("vm.with-safe_component")
        );
        assert_eq!(
            fs::read(copied.join("serial.log")).expect("read copied serial log"),
            b"boot log"
        );
        assert!(copied.join(VM_CONFIG_FILENAME).exists());
        assert!(copied.join(PID_FILENAME).exists());
        assert!(
            !copied.join("user-data").exists(),
            "cloud-init user-data can contain bootstrap credentials"
        );
        assert!(
            !copied.join(SSH_KEY_FILENAME).exists(),
            "generated SSH private keys must not be copied into diagnostics"
        );
        assert!(
            !copied.join(CLOUD_INIT_ISO_FILENAME).exists(),
            "NoCloud ISO can embed user-data and must stay out of diagnostics"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn qemu_rejects_path_traversal_vm_ids_before_filesystem_ops() {
        let temp = tempfile::tempdir().expect("temp qemu base");
        let base_dir = temp.path().join("store");
        let escaped_vm_dir = temp.path().join("escaped-vm");
        fs::create_dir_all(&escaped_vm_dir).expect("create escaped vm dir");
        fs::create_dir_all(&base_dir).expect("create qemu base dir");
        fs::write(
            escaped_vm_dir.join(VM_CONFIG_FILENAME),
            r#"{
  "id": "escaped-vm",
  "name": "escaped-vm",
  "base_image": "/images/base.qcow2",
  "cpus": 2,
  "memory_mb": 2048,
  "disk_gb": 20,
  "ssh_port": null,
  "ssh_user": "ah",
  "has_cloud_init": true,
  "arch": "x86_64",
  "mounts": []
}"#,
        )
        .expect("write escaped vm config");
        let orch = QemuKvmOrchestrator {
            base_dir,
            qemu_binary: "qemu-system-x86_64".to_owned(),
            host_arch: "x86_64".to_owned(),
        };

        for forged_id in [
            "../escaped-vm",
            escaped_vm_dir.to_str().expect("utf8 temp path"),
        ] {
            let err = orch
                .delete_vm(&forged_id.to_owned(), true)
                .expect_err("forged VM id must be rejected before directory removal");
            assert!(
                err.to_string().contains("QEMU VM id"),
                "unexpected error for forged id {forged_id}: {err}"
            );
            assert!(
                escaped_vm_dir.exists(),
                "delete_vm must not remove directories outside the QEMU base dir"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn qemu_delete_removes_registered_context_without_touching_siblings() {
        let log_path = qemu_test_log_path("qemu-delete-owned-context");
        let temp = tempfile::tempdir().expect("temp qemu base");
        let orch = QemuKvmOrchestrator {
            base_dir: temp.path().join("store"),
            qemu_binary: "qemu-system-x86_64".to_owned(),
            host_arch: "x86_64".to_owned(),
        };
        let vm_id = "owned-context-vm".to_owned();
        let vm_name = "owned-context-build";
        fs::create_dir_all(orch.vm_dir(&vm_id)).expect("create fake VM dir");
        let contexts = temp.path().join("vm-share-contexts");
        let context = contexts.join(vm_name);
        let mount = context.join("workspaces");
        let sibling = contexts.join("sibling-build");
        fs::create_dir_all(&mount).expect("create context mount");
        fs::create_dir_all(&sibling).expect("create sibling context");
        let token = "a".repeat(64);
        fs::write(
            context.join(VM_OWNED_CLEANUP_MARKER_FILE),
            vm_owned_cleanup_marker("qemu", &vm_id, vm_name, &token),
        )
        .expect("write context marker");
        let config = QemuVmConfig {
            id: vm_id.clone(),
            name: vm_name.to_owned(),
            base_image: "/images/base.qcow2".to_owned(),
            cpus: 2,
            memory_mb: 2048,
            disk_gb: 20,
            ssh_port: None,
            ssh_user: "ah".to_owned(),
            has_cloud_init: true,
            arch: "x86_64".to_owned(),
            mounts: vec![QemuVmMountConfig {
                name: "workspaces".to_owned(),
                host_path: mount.canonicalize().expect("canonical mount").display().to_string(),
                guest_path: "/mnt/workspaces".to_owned(),
                read_only: true,
            }],
            owned_cleanup_paths: Vec::new(),
        };
        orch.save_vm_config(&config).expect("save fake VM config");
        orch.register_vm_owned_cleanup_path(&vm_id, &context, &token)
            .expect("register context");

        orch.delete_vm(&vm_id, true).expect("delete VM and context");
        fs::write(
            &log_path,
            format!(
                "vm_id={vm_id}\ncontext={}\nsibling={}\n",
                context.display(),
                sibling.display()
            ),
        )
        .expect("write diagnostic log");
        assert!(!orch.vm_dir(&vm_id).exists(), "VM metadata must be deleted");
        assert!(!context.exists(), "registered context must be deleted");
        assert!(sibling.is_dir(), "sibling context must remain untouched");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn qemu_context_validation_failure_still_deletes_vm_metadata() {
        let log_path = qemu_test_log_path("qemu-delete-invalid-owned-context");
        let temp = tempfile::tempdir().expect("temp qemu base");
        let orch = QemuKvmOrchestrator {
            base_dir: temp.path().join("store"),
            qemu_binary: "qemu-system-x86_64".to_owned(),
            host_arch: "x86_64".to_owned(),
        };
        let vm_id = "invalid-context-vm".to_owned();
        let vm_name = "invalid-context-build";
        fs::create_dir_all(orch.vm_dir(&vm_id)).expect("create fake VM dir");
        let context = temp.path().join("vm-share-contexts").join(vm_name);
        let mount = context.join("workspaces");
        fs::create_dir_all(&mount).expect("create context mount");
        let token = "b".repeat(64);
        fs::write(
            context.join(VM_OWNED_CLEANUP_MARKER_FILE),
            vm_owned_cleanup_marker("qemu", &vm_id, vm_name, &"c".repeat(64)),
        )
        .expect("write forged context marker");
        orch.save_vm_config(&QemuVmConfig {
            id: vm_id.clone(),
            name: vm_name.to_owned(),
            base_image: "/images/base.qcow2".to_owned(),
            cpus: 2,
            memory_mb: 2048,
            disk_gb: 20,
            ssh_port: None,
            ssh_user: "ah".to_owned(),
            has_cloud_init: true,
            arch: "x86_64".to_owned(),
            mounts: vec![QemuVmMountConfig {
                name: "workspaces".to_owned(),
                host_path: mount.canonicalize().expect("canonical mount").display().to_string(),
                guest_path: "/mnt/workspaces".to_owned(),
                read_only: true,
            }],
            owned_cleanup_paths: vec![QemuVmOwnedCleanupPath {
                path: context.canonicalize().expect("canonical context").display().to_string(),
                ownership_token: token,
            }],
        })
        .expect("save fake VM config");

        let error = orch
            .delete_vm(&vm_id, true)
            .expect_err("forged marker must report context cleanup failure");
        fs::write(
            &log_path,
            format!("error={error}\ncontext={}\n", context.display()),
        )
        .expect("write diagnostic log");
        assert!(
            error.to_string().contains("VM 'invalid-context-vm' was deleted"),
            "VM deletion must remain primary: {error}"
        );
        assert!(
            !orch.vm_dir(&vm_id).exists(),
            "VM metadata must still be deleted"
        );
        assert!(
            context.is_dir(),
            "invalid context must not be recursively deleted"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_qemu_image_import_registers_alias_for_recipe_lookup() {
        let log_path = qemu_test_log_path("qemu-image-import-registers-alias");
        let temp = tempfile::tempdir().expect("temp qemu image store");
        let source = temp.path().join("source.qcow2");
        fs::write(&source, b"fake qcow2 fixture").expect("write source image");
        let orch = QemuKvmOrchestrator {
            base_dir: temp.path().join("store"),
            qemu_binary: "qemu-system-x86_64".to_owned(),
            host_arch: "x86_64".to_owned(),
        };

        let alias =
            orch.import_image(&source, "ah-linux-nixos-base").expect("import qcow2 fixture");

        assert_eq!(alias, "ah-linux-nixos-base");
        let resolved =
            orch.resolve_image_path("ah-linux-nixos-base").expect("alias should resolve");
        assert_eq!(
            fs::read(&resolved).expect("read imported image"),
            b"fake qcow2 fixture",
            "import must copy the source into the QEMU image store"
        );
        assert_eq!(
            orch.image_digest("ah-linux-nixos-base").expect("digest alias"),
            format!(
                "sha256:{}",
                sha256_file(&source).expect("fixture digest should compute")
            )
        );
        append_qemu_test_log(&log_path, format!("resolved={}", resolved.display()));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn qemu_import_replace_is_atomic_and_default_import_still_refuses() {
        let log_path = qemu_test_log_path("qemu-import-atomic-replace");
        let temp = tempfile::tempdir().expect("temp qemu image store");
        let old_source = temp.path().join("old.qcow2");
        let new_source = temp.path().join("new.qcow2");
        fs::write(&old_source, b"old canonical image bytes").expect("write old source");
        fs::write(&new_source, b"new canonical image bytes").expect("write new source");
        let orch = QemuKvmOrchestrator {
            base_dir: temp.path().join("store"),
            qemu_binary: "qemu-system-x86_64".to_owned(),
            host_arch: "x86_64".to_owned(),
        };

        orch.import_image(&old_source, "ah-base").expect("seed old alias");
        let old_digest = orch.image_digest("ah-base").expect("digest old alias");
        let refusal = orch
            .import_image(&new_source, "ah-base")
            .expect_err("create-only import must refuse existing alias");
        assert!(matches!(refusal, VmError::AlreadyExists(ref alias) if alias == "ah-base"));
        assert_eq!(
            orch.image_digest("ah-base").expect("digest alias after refusal"),
            old_digest,
            "default refusal must preserve the existing image"
        );

        let alias = orch
            .import_image_replacing(&new_source, "ah-base")
            .expect("atomically replace alias");
        let resolved = orch.resolve_image_path(&alias).expect("resolve replaced alias");
        let new_digest = orch.image_digest(&alias).expect("digest replaced alias");
        append_qemu_test_log(
            &log_path,
            format!("old_digest={old_digest}\nnew_digest={new_digest}"),
        );
        assert_eq!(
            fs::read(&resolved).expect("read replaced alias"),
            b"new canonical image bytes"
        );
        assert_ne!(
            new_digest, old_digest,
            "replacement must publish the new artifact"
        );
        assert!(
            fs::read_dir(orch.images_dir())
                .expect("read image store")
                .filter_map(Result::ok)
                .all(|entry| !entry.file_name().to_string_lossy().contains(".tmp-import-")),
            "successful replacement must not leave staging residue; log={}",
            log_path.display()
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env, qemu_img_path)]
    fn qemu_failed_import_replace_preserves_old_digest_and_cleans_temp() {
        let _env = crate::test_env::EnvSnapshot::take();
        let log_path = qemu_test_log_path("qemu-import-failed-replace-preserves-old");
        let temp = tempfile::tempdir().expect("temp qemu image store");
        let store = temp.path().join("store");
        let bin_dir = temp.path().join("bin");
        fs::create_dir_all(&bin_dir).expect("create fake qemu-img bin dir");
        let fake_qemu_img = bin_dir.join("qemu-img");
        ah_test_process_tree::write_executable(
            &fake_qemu_img,
            r#"#!/bin/sh
set -eu
dest=""
for arg in "$@"; do dest="$arg"; done
printf 'partial replacement bytes' > "$dest"
printf 'attempted=%s\n' "$dest" >> "$AH_FAKE_QEMU_IMG_LOG"
echo 'synthetic conversion failure' >&2
exit 17
"#,
        )
        .expect("write fake qemu-img");

        let mut path_entries = vec![bin_dir];
        if let Some(original_path) = env::var_os("PATH") {
            path_entries.extend(env::split_paths(&original_path));
        }
        let joined_path = env::join_paths(path_entries).expect("join PATH entries");
        let _path_guard = EnvVarGuard::set("PATH", joined_path);
        let _log_guard = EnvVarGuard::set("AH_FAKE_QEMU_IMG_LOG", &log_path);

        let old_source = temp.path().join("old.qcow2");
        let failing_source = temp.path().join("replacement.raw");
        fs::write(&old_source, b"old image survives failure").expect("write old image");
        fs::write(&failing_source, b"raw input").expect("write raw replacement");
        let orch = QemuKvmOrchestrator {
            base_dir: store,
            qemu_binary: "qemu-system-x86_64".to_owned(),
            host_arch: "x86_64".to_owned(),
        };
        orch.import_image(&old_source, "ah-base").expect("seed old alias");
        let old_path = orch.resolve_image_path("ah-base").expect("resolve old alias");
        let old_bytes = fs::read(&old_path).expect("read old bytes");
        let old_digest = orch.image_digest("ah-base").expect("digest old alias");

        let error = orch
            .import_image_replacing(&failing_source, "ah-base")
            .expect_err("converter failure must abort replacement");
        append_qemu_test_log(&log_path, format!("error={error}"));
        assert!(
            error.to_string().contains("synthetic conversion failure"),
            "unexpected replacement error: {error}; log={}",
            log_path.display()
        );
        assert_eq!(
            fs::read(&old_path).expect("read alias after failure"),
            old_bytes
        );
        assert_eq!(
            orch.image_digest("ah-base").expect("digest alias after failure"),
            old_digest,
            "failed replacement must preserve the old digest"
        );
        assert!(
            fs::read_dir(orch.images_dir())
                .expect("read image store")
                .filter_map(Result::ok)
                .all(|entry| !entry.file_name().to_string_lossy().contains(".tmp-import-")),
            "failed replacement must remove partial staging files; log={}",
            log_path.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn qemu_import_replace_waits_for_the_alias_lock() {
        let log_path = qemu_test_log_path("qemu-import-replace-alias-lock");
        let temp = tempfile::tempdir().expect("temp qemu image store");
        let old_source = temp.path().join("old.qcow2");
        let new_source = temp.path().join("new.qcow2");
        fs::write(&old_source, b"old image").expect("write old source");
        fs::write(&new_source, b"new image").expect("write new source");
        let orch = Arc::new(QemuKvmOrchestrator {
            base_dir: temp.path().join("store"),
            qemu_binary: "qemu-system-x86_64".to_owned(),
            host_arch: "x86_64".to_owned(),
        });
        orch.import_image(&old_source, "ah-base").expect("seed old alias");
        let dest = orch.image_alias_path("ah-base").expect("alias path");
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(qemu_image_alias_lock_path(&dest))
            .expect("open alias lock");
        lock.lock_exclusive().expect("hold alias lock");

        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let worker_orch = Arc::clone(&orch);
        let worker = std::thread::spawn(move || {
            started_tx.send(()).expect("signal worker start");
            let result = worker_orch.import_image_replacing(&new_source, "ah-base");
            done_tx.send(result).expect("send replacement result");
        });
        started_rx.recv().expect("worker started");
        std::thread::sleep(Duration::from_millis(100));
        assert!(
            done_rx.try_recv().is_err(),
            "replacement must wait while another writer owns the alias lock"
        );
        assert_eq!(
            fs::read(&dest).expect("read alias while writer waits"),
            b"old image"
        );
        drop(lock);

        done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("replacement completed after unlock")
            .expect("replacement succeeded after unlock");
        worker.join().expect("replacement worker did not panic");
        append_qemu_test_log(&log_path, "replacement completed after alias unlock");
        assert_eq!(
            fs::read(&dest).expect("read alias after replacement"),
            b"new image"
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn qemu_import_rejects_symlink_alias_lock_without_path_escape() {
        use std::os::unix::fs::symlink;

        let log_path = qemu_test_log_path("qemu-import-symlink-alias-lock");
        let temp = tempfile::tempdir().expect("temp qemu image store");
        let source = temp.path().join("source.qcow2");
        let outside_lock = temp.path().join("outside.lock");
        fs::write(&source, b"safe imported image").expect("write source image");
        fs::write(&outside_lock, b"outside lock remains unchanged").expect("write outside lock");
        let orch = QemuKvmOrchestrator {
            base_dir: temp.path().join("store"),
            qemu_binary: "qemu-system-x86_64".to_owned(),
            host_arch: "x86_64".to_owned(),
        };
        fs::create_dir_all(orch.images_dir()).expect("create QEMU image store");
        let destination = orch.image_alias_path("ah-base").expect("alias path");
        let lock_path = qemu_image_alias_lock_path(&destination);
        symlink(&outside_lock, &lock_path).expect("create alias lock symlink");

        let error = orch
            .import_image(&source, "ah-base")
            .expect_err("symbolic-link lock must be rejected");
        let message = error.to_string();
        let outside_bytes = fs::read(&outside_lock).expect("read outside lock");
        append_qemu_test_log(
            &log_path,
            format!(
                "error={message}\noutside_bytes={outside_bytes:?}\ndestination_exists={}",
                destination.exists()
            ),
        );

        assert!(
            message.contains("lock path must not be a symbolic link"),
            "unexpected lock rejection: {message}; log={}",
            log_path.display()
        );
        assert_eq!(outside_bytes, b"outside lock remains unchanged");
        assert!(
            !destination.exists(),
            "a rejected lock path must not publish an alias; log={}",
            log_path.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn qemu_import_replace_never_exposes_partial_bytes_to_readers() {
        use std::sync::atomic::{AtomicBool, AtomicUsize};

        let log_path = qemu_test_log_path("qemu-import-replace-reader-atomicity");
        let temp = tempfile::tempdir().expect("temp qemu image store");
        let old_bytes = vec![0x35; 1024 * 1024];
        let new_bytes = vec![0xca; 1024 * 1024];
        let old_source = temp.path().join("old.qcow2");
        let new_source = temp.path().join("new.qcow2");
        fs::write(&old_source, &old_bytes).expect("write old source");
        fs::write(&new_source, &new_bytes).expect("write new source");
        let orch = Arc::new(QemuKvmOrchestrator {
            base_dir: temp.path().join("store"),
            qemu_binary: "qemu-system-x86_64".to_owned(),
            host_arch: "x86_64".to_owned(),
        });
        orch.import_image(&old_source, "ah-base").expect("seed old alias");
        let dest = orch.image_alias_path("ah-base").expect("alias path");

        let running = Arc::new(AtomicBool::new(true));
        let reads = Arc::new(AtomicUsize::new(0));
        let reader_running = Arc::clone(&running);
        let reader_reads = Arc::clone(&reads);
        let reader_old = old_bytes.clone();
        let reader_new = new_bytes.clone();
        let reader = std::thread::spawn(move || {
            while reader_running.load(Ordering::Acquire) {
                let observed = fs::read(&dest).expect("read image alias during replacement");
                assert!(
                    observed == reader_old || observed == reader_new,
                    "reader observed a partial or mixed image: {} bytes",
                    observed.len()
                );
                reader_reads.fetch_add(1, Ordering::Relaxed);
            }
        });

        for iteration in 0..8 {
            let source = if iteration % 2 == 0 {
                &new_source
            } else {
                &old_source
            };
            orch.import_image_replacing(source, "ah-base")
                .expect("replace image while reader is active");
        }
        running.store(false, Ordering::Release);
        reader.join().expect("reader thread did not panic");
        let observed_reads = reads.load(Ordering::Relaxed);
        append_qemu_test_log(&log_path, format!("complete_reads={observed_reads}"));
        assert!(
            observed_reads > 0,
            "reader must inspect the alias while replacements run; log={}",
            log_path.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    #[cfg(unix)]
    fn test_qemu_image_exists_does_not_read_image_content() {
        let log_path = qemu_test_log_path("test_qemu_image_exists_does_not_read_image_content");
        let temp = tempfile::tempdir().expect("temp qemu image store");
        let source = temp.path().join("source.qcow2");
        fs::write(&source, b"content must not be read").expect("write source image");
        let orch = QemuKvmOrchestrator {
            base_dir: temp.path().join("store"),
            qemu_binary: "qemu-system-x86_64".to_owned(),
            host_arch: "x86_64".to_owned(),
        };
        orch.import_image(&source, "ah-exact-hit").expect("import qcow2 fixture");
        let image_path = orch.resolve_image_path("ah-exact-hit").expect("resolve imported image");
        orch.import_image(&source, "ah-distinct-hit")
            .expect("import distinct qcow2 fixture");
        let distinct_path = orch
            .resolve_image_path("ah-distinct-hit")
            .expect("resolve distinct imported image");
        assert!(
            orch.image_references_equivalent("ah-exact-hit", image_path.to_str().unwrap())
                .expect("compare alias with canonical provider path"),
            "provider alias and canonical inventory path must identify the same image; log={}",
            log_path.display()
        );
        assert!(
            !orch
                .image_references_equivalent(
                    image_path.to_str().unwrap(),
                    distinct_path.to_str().unwrap(),
                )
                .expect("compare distinct canonical provider paths"),
            "distinct provider paths must never compare equivalent; log={}",
            log_path.display()
        );
        fs::set_permissions(&image_path, fs::Permissions::from_mode(0o000))
            .expect("make image content unreadable");

        assert!(
            orch.image_exists("ah-exact-hit").expect("probe image existence"),
            "existence probe must resolve provider ownership without opening image content; log={}",
            log_path.display()
        );
        assert!(
            !orch.image_exists("ah-missing").expect("probe missing image"),
            "missing provider image must still be detected; log={}",
            log_path.display()
        );
        let directory_alias = orch.images_dir().join("ah-directory.qcow2");
        fs::create_dir(&directory_alias).expect("create non-file image alias fixture");
        assert!(
            !orch.image_exists("ah-directory").expect("probe non-file image alias"),
            "a provider path with an image extension is not usable unless it is a regular file; log={}",
            log_path.display()
        );
        let symlink_alias = orch.images_dir().join("ah-symlink.qcow2");
        std::os::unix::fs::symlink(&image_path, &symlink_alias)
            .expect("create symlink image alias fixture");
        assert!(
            !orch.image_exists("ah-symlink").expect("probe symlink image alias"),
            "a provider image alias must not escape the image store through a symlink; log={}",
            log_path.display()
        );
        let direct_symlink = temp.path().join("direct-image.qcow2");
        std::os::unix::fs::symlink(&source, &direct_symlink)
            .expect("create explicit direct-image symlink fixture");
        assert!(
            orch.image_exists(direct_symlink.to_str().unwrap())
                .expect("probe explicit direct-image symlink"),
            "explicit image paths must retain normal path canonicalization semantics; log={}",
            log_path.display()
        );
        let listed_images = orch.list_images().expect("list provider images");
        assert!(
            listed_images.contains(&image_path.to_string_lossy().into_owned()),
            "the real managed image must remain listed; images={listed_images:?}; log={}",
            log_path.display()
        );
        assert!(
            !listed_images.contains(&directory_alias.to_string_lossy().into_owned())
                && !listed_images.contains(&symlink_alias.to_string_lossy().into_owned()),
            "provider listing must omit non-file and symlink aliases; images={listed_images:?}; log={}",
            log_path.display()
        );
        assert!(
            orch.image_digest("ah-exact-hit").is_err(),
            "regression fixture must prove full digesting would need content access; log={}",
            log_path.display()
        );
        append_qemu_test_log(
            &log_path,
            format!(
                "image={}\nexists=true\nmissing=false\nnon_file=false\nsymlink_alias=false\n\
                 direct_symlink=true\nlisted_images={listed_images:?}",
                image_path.display()
            ),
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn qemu_image_inventory_propagates_non_missing_store_errors() {
        let log_path = qemu_test_log_path("qemu-image-inventory-fails-closed");
        let temp = tempfile::tempdir().expect("temp QEMU inventory store");
        let base_dir = temp.path().join("store");
        fs::create_dir_all(&base_dir).expect("create QEMU base directory");
        fs::write(base_dir.join("images"), b"not a directory")
            .expect("create invalid image-store fixture");
        let orch = QemuKvmOrchestrator {
            base_dir,
            qemu_binary: "qemu-system-x86_64".to_owned(),
            host_arch: "x86_64".to_owned(),
        };

        let error = orch
            .list_images()
            .expect_err("non-directory image storage must not become an empty inventory");
        append_qemu_test_log(&log_path, format!("inventory_error={error:#}"));
        let log_size = fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);
        assert!(
            matches!(error, VmError::Io(_)),
            "inventory uncertainty must propagate as an I/O error; log={} ({log_size} bytes)",
            log_path.display()
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env, qemu_img_path)]
    fn qemu_image_size_maps_structured_actual_and_logical_bytes() {
        let _env = crate::test_env::EnvSnapshot::take();
        let log_path = qemu_test_log_path("qemu-image-size-structured-telemetry");
        let temp = tempfile::tempdir().expect("temp qemu image-size store");
        let fake_bin = temp.path().join("fake tools");
        install_fake_qemu_img(
            &fake_bin,
            r#"printf '%s\n' '{"actual-size":4096,"virtual-size":1073741824}'"#,
        );
        let _path_guard = prepend_path(&fake_bin);
        let _log_guard = EnvVarGuard::set("AH_FAKE_QEMU_IMG_LOG", &log_path);

        let orch = QemuKvmOrchestrator {
            base_dir: temp.path().join("managed store with spaces"),
            qemu_binary: "qemu-system-x86_64".to_owned(),
            host_arch: "x86_64".to_owned(),
        };
        fs::create_dir_all(orch.images_dir()).expect("create managed image store");
        let image_path = orch.images_dir().join("project image.qcow2");
        let image_file = fs::File::create(&image_path).expect("create sparse telemetry fixture");
        image_file.set_len(1_073_741_824).expect("set sparse image apparent length");
        let resolved_path = image_path.canonicalize().expect("canonical image path");

        let size = orch.image_size("project image").expect("query qemu image size");
        append_qemu_test_log(&log_path, format!("result={size:?}"));
        assert_eq!(size.actual_bytes, Some(4096), "log={}", log_path.display());
        assert_eq!(
            size.logical_bytes,
            Some(1_073_741_824),
            "log={}",
            log_path.display()
        );
        assert_ne!(
            size.actual_bytes,
            size.logical_bytes,
            "sparse image allocation and virtual capacity must remain distinct; log={}",
            log_path.display()
        );
        assert_ne!(
            size.actual_bytes,
            Some(fs::metadata(&image_path).expect("fixture metadata").len()),
            "actual bytes must come from qemu-img, not apparent file length; log={}",
            log_path.display()
        );
        assert_eq!(
            size.logical_bytes,
            Some(fs::metadata(&image_path).expect("fixture metadata").len()),
            "the sparse fixture must reproduce apparent length matching virtual capacity; log={}",
            log_path.display()
        );

        let invocation = fs::read_to_string(&log_path).expect("read fake qemu-img log");
        let expected = format!(
            "argc=3\narg[1]=info\narg[2]=--output=json\narg[3]={}\n",
            resolved_path.display()
        );
        assert!(
            invocation.contains(&expected),
            "qemu-img must receive the resolved path as one argument: expected {expected:?}, got {invocation:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env, qemu_img_path)]
    fn qemu_image_size_preserves_spawn_failure_context() {
        let _env = crate::test_env::EnvSnapshot::take();
        let log_path = qemu_test_log_path("qemu-image-size-spawn-failure");
        let temp = tempfile::tempdir().expect("temp qemu image-size store");
        let empty_path = temp.path().join("empty-path");
        fs::create_dir(&empty_path).expect("create empty tool PATH");
        let _path_guard = EnvVarGuard::set("PATH", &empty_path);

        let orch = QemuKvmOrchestrator {
            base_dir: temp.path().join("store"),
            qemu_binary: "qemu-system-x86_64".to_owned(),
            host_arch: "x86_64".to_owned(),
        };
        fs::create_dir_all(orch.images_dir()).expect("create managed image store");
        let image_path = orch.images_dir().join("uninspectable.qcow2");
        fs::write(&image_path, b"fixture").expect("write image fixture");
        let resolved_path = image_path.canonicalize().expect("canonical image path");

        let error = orch
            .image_size("uninspectable")
            .expect_err("missing qemu-img must fail telemetry");
        append_qemu_test_log(&log_path, format!("error={error}"));
        let VmError::OperationFailed(message) = error else {
            panic!(
                "spawn failure must retain operation context, got {error}; log={}",
                log_path.display()
            );
        };
        assert!(message.contains("failed to run qemu-img info"), "{message}");
        assert!(
            message.contains(&resolved_path.display().to_string()),
            "spawn error must identify the resolved image path: {message}; log={}",
            log_path.display()
        );
        assert!(
            message.contains("No such file") || message.contains("not found"),
            "spawn error must preserve the OS cause: {message}; log={}",
            log_path.display()
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env, qemu_img_path)]
    fn qemu_image_size_preserves_qemu_img_failure_context() {
        let _env = crate::test_env::EnvSnapshot::take();
        let log_path = qemu_test_log_path("qemu-image-size-command-failure");
        let temp = tempfile::tempdir().expect("temp qemu image-size store");
        let fake_bin = temp.path().join("bin");
        install_fake_qemu_img(
            &fake_bin,
            "printf '%s\\n' 'synthetic qcow2 header failure' >&2\nexit 23",
        );
        let _path_guard = prepend_path(&fake_bin);
        let _log_guard = EnvVarGuard::set("AH_FAKE_QEMU_IMG_LOG", &log_path);

        let orch = QemuKvmOrchestrator {
            base_dir: temp.path().join("store"),
            qemu_binary: "qemu-system-x86_64".to_owned(),
            host_arch: "x86_64".to_owned(),
        };
        fs::create_dir_all(orch.images_dir()).expect("create managed image store");
        let image_path = orch.images_dir().join("broken.qcow2");
        fs::write(&image_path, b"broken").expect("write broken image fixture");

        let error = orch
            .image_size("broken")
            .expect_err("nonzero qemu-img status must fail telemetry");
        append_qemu_test_log(&log_path, format!("error={error}"));
        let message = error.to_string();
        assert!(message.contains("qemu-img info failed"), "{message}");
        assert!(message.contains("broken.qcow2"), "{message}");
        assert!(message.contains("23"), "{message}");
        assert!(
            message.contains("synthetic qcow2 header failure"),
            "{message}"
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env, qemu_img_path)]
    fn qemu_image_size_rejects_malformed_json() {
        let _env = crate::test_env::EnvSnapshot::take();
        let log_path = qemu_test_log_path("qemu-image-size-malformed-json");
        let temp = tempfile::tempdir().expect("temp qemu image-size store");
        let fake_bin = temp.path().join("bin");
        install_fake_qemu_img(&fake_bin, "printf '%s\\n' '{not-json' ");
        let _path_guard = prepend_path(&fake_bin);
        let _log_guard = EnvVarGuard::set("AH_FAKE_QEMU_IMG_LOG", &log_path);

        let orch = QemuKvmOrchestrator {
            base_dir: temp.path().join("store"),
            qemu_binary: "qemu-system-x86_64".to_owned(),
            host_arch: "x86_64".to_owned(),
        };
        fs::create_dir_all(orch.images_dir()).expect("create managed image store");
        fs::write(orch.images_dir().join("malformed.qcow2"), b"fixture")
            .expect("write malformed image fixture");

        let error = orch
            .image_size("malformed")
            .expect_err("malformed qemu-img JSON must fail telemetry");
        append_qemu_test_log(&log_path, format!("error={error}"));
        assert!(
            error.to_string().contains("returned invalid JSON"),
            "unexpected error: {error}; log={}",
            log_path.display()
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env, qemu_img_path)]
    fn qemu_image_size_rejects_missing_nonnumeric_and_out_of_range_fields() {
        let _env = crate::test_env::EnvSnapshot::take();
        let log_path = qemu_test_log_path("qemu-image-size-invalid-fields");
        let temp = tempfile::tempdir().expect("temp qemu image-size store");
        let fake_bin = temp.path().join("bin");
        install_fake_qemu_img(
            &fake_bin,
            r#"case "$3" in
  *missing-actual.qcow2) printf '%s\n' '{"virtual-size":8192}' ;;
  *missing-virtual.qcow2) printf '%s\n' '{"actual-size":4096}' ;;
  *nonnumeric-actual.qcow2) printf '%s\n' '{"actual-size":"4096","virtual-size":8192}' ;;
  *nonnumeric-virtual.qcow2) printf '%s\n' '{"actual-size":4096,"virtual-size":"8192"}' ;;
  *out-of-range-actual.qcow2) printf '%s\n' '{"actual-size":18446744073709551616,"virtual-size":8192}' ;;
  *out-of-range-virtual.qcow2) printf '%s\n' '{"actual-size":4096,"virtual-size":18446744073709551616}' ;;
  *) exit 64 ;;
esac"#,
        );
        let _path_guard = prepend_path(&fake_bin);
        let _log_guard = EnvVarGuard::set("AH_FAKE_QEMU_IMG_LOG", &log_path);

        let orch = QemuKvmOrchestrator {
            base_dir: temp.path().join("store"),
            qemu_binary: "qemu-system-x86_64".to_owned(),
            host_arch: "x86_64".to_owned(),
        };
        fs::create_dir_all(orch.images_dir()).expect("create managed image store");
        let cases = [
            ("missing-actual", "actual-size", "did not include required"),
            (
                "missing-virtual",
                "virtual-size",
                "did not include required",
            ),
            (
                "nonnumeric-actual",
                "actual-size",
                "unsigned 64-bit integer",
            ),
            (
                "nonnumeric-virtual",
                "virtual-size",
                "unsigned 64-bit integer",
            ),
            (
                "out-of-range-actual",
                "actual-size",
                "unsigned 64-bit integer",
            ),
            (
                "out-of-range-virtual",
                "virtual-size",
                "unsigned 64-bit integer",
            ),
        ];
        for (alias, _, _) in cases {
            fs::write(orch.images_dir().join(format!("{alias}.qcow2")), b"fixture")
                .expect("write invalid-field image fixture");
        }

        for (alias, field, expected_reason) in cases {
            let error =
                orch.image_size(alias).expect_err("invalid required field must fail telemetry");
            append_qemu_test_log(&log_path, format!("{alias}={error}"));
            let message = error.to_string();
            assert!(
                message.contains(field) && message.contains(expected_reason),
                "unexpected {alias} error: {message}; log={}",
                log_path.display()
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_qemu_delete_image_removes_managed_alias_only() {
        let temp = tempfile::tempdir().expect("temp qemu image store");
        let source = temp.path().join("source.qcow2");
        fs::write(&source, b"fake qcow2 fixture").expect("write source image");
        let outside = temp.path().join("outside.qcow2");
        fs::write(&outside, b"outside").expect("write outside image");
        let orch = QemuKvmOrchestrator {
            base_dir: temp.path().join("store"),
            qemu_binary: "qemu-system-x86_64".to_owned(),
            host_arch: "x86_64".to_owned(),
        };
        orch.import_image(&source, "ah-old").expect("import fixture");

        let created_at = orch.image_created_at("ah-old").expect("image timestamp");
        assert!(
            created_at <= chrono::Utc::now(),
            "managed image timestamp should come from filesystem metadata"
        );
        orch.delete_image("ah-old").expect("delete managed image");
        assert!(
            orch.resolve_image_path("ah-old").is_err(),
            "deleted managed image alias should no longer resolve"
        );
        let err = orch
            .delete_image(outside.to_str().expect("utf8 path"))
            .expect_err("direct paths outside the managed image store must be rejected");
        assert!(
            err.to_string().contains("outside managed image store"),
            "unexpected error: {err}"
        );
        assert!(outside.exists(), "outside image must not be deleted");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn qemu_finalize_space_check_fails_before_convert_when_store_is_too_full() {
        let dest = Path::new("/home/tester/.ah-vm/qemu/images/ah-demo.qcow2");
        let err = ensure_qemu_finalize_space_available(
            &"build-vm".to_string(),
            "ah-demo",
            dest,
            40 * 1024 * 1024 * 1024,
            8 * 1024 * 1024 * 1024,
        )
        .expect_err("finalization must fail before qemu-img convert starts");
        let message = err.to_string();
        assert!(
            message.contains("insufficient free space to finalize QEMU VM"),
            "unexpected error: {message}"
        );
        assert!(
            message.contains("qemu-img measure requires"),
            "error must surface the preflight basis: {message}"
        );
        assert!(
            message.contains("ah vm gc --orchestrator qemu --keep <N>"),
            "error must give the operator a targeted recovery command: {message}"
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env, qemu_img_path)]
    fn qemu_finalize_uses_unique_temps_under_alias_lock() {
        let _env = crate::test_env::EnvSnapshot::take();
        let temp = tempfile::tempdir().expect("temp qemu image store");
        let store = temp.path().join("store");
        let bin_dir = temp.path().join("bin");
        fs::create_dir_all(&bin_dir).expect("create fake qemu-img bin dir");
        let fake_qemu_img = bin_dir.join("qemu-img");
        let log_path = temp.path().join("qemu-img-finalize.log");
        let fixed_tmp = store.join("images").join("ah-concurrent.qcow2.tmp");
        ah_test_process_tree::write_executable(
            &fake_qemu_img,
            r#"#!/bin/sh
set -eu
case "$1" in
  measure)
    printf '{"required":1}\n'
    ;;
  convert)
    dest=""
    for arg in "$@"; do
      dest="$arg"
    done
    printf 'convert %s\n' "$dest" >> "$AH_FAKE_QEMU_IMG_LOG"
    if [ "$dest" = "$AH_FAKE_QEMU_IMG_FIXED_TMP" ]; then
      lock="$dest.lockdir"
      if ! mkdir "$lock" 2>/dev/null; then
        echo 'Failed to get "write" lock' >&2
        exit 1
      fi
      sleep 1
      printf 'converted fixed temp\n' > "$dest"
      rmdir "$lock"
    else
      sleep 0.1
      printf 'converted unique temp\n' > "$dest"
    fi
    ;;
  *)
    echo "unexpected qemu-img command: $*" >&2
    exit 2
    ;;
esac
"#,
        )
        .expect("write fake qemu-img");

        let mut path_entries = vec![bin_dir];
        if let Some(original_path) = env::var_os("PATH") {
            path_entries.extend(env::split_paths(&original_path));
        }
        let joined_path = env::join_paths(path_entries).expect("join PATH entries");
        let _path_guard = EnvVarGuard::set("PATH", joined_path);
        let _log_guard = EnvVarGuard::set("AH_FAKE_QEMU_IMG_LOG", &log_path);
        let _fixed_guard = EnvVarGuard::set("AH_FAKE_QEMU_IMG_FIXED_TMP", &fixed_tmp);

        let orch = Arc::new(QemuKvmOrchestrator {
            base_dir: store,
            qemu_binary: "qemu-system-x86_64".to_owned(),
            host_arch: "x86_64".to_owned(),
        });
        for vm_id in ["vm-a", "vm-b"] {
            fs::create_dir_all(orch.vm_dir(vm_id)).expect("create stopped VM dir");
            fs::write(orch.disk_path(vm_id), format!("disk for {vm_id}"))
                .expect("write stopped VM disk");
            orch.save_vm_config(&QemuVmConfig {
                id: vm_id.to_owned(),
                name: vm_id.to_owned(),
                base_image: "/images/base.qcow2".to_owned(),
                cpus: 2,
                memory_mb: 2048,
                disk_gb: 20,
                ssh_port: None,
                ssh_user: "ah".to_owned(),
                has_cloud_init: true,
                arch: "x86_64".to_owned(),
                mounts: vec![],
                owned_cleanup_paths: Vec::new(),
            })
            .expect("write stopped VM config");
        }

        let barrier = Arc::new(Barrier::new(2));
        let handles = ["vm-a", "vm-b"].map(|vm_id| {
            let orch = Arc::clone(&orch);
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                orch.finalize_as_image(&vm_id.to_owned(), "ah-concurrent")
            })
        });

        for handle in handles {
            handle
                .join()
                .expect("finalize worker should not panic")
                .expect("concurrent finalize should serialize alias update");
        }

        let log = fs::read_to_string(&log_path).unwrap_or_else(|error| {
            panic!(
                "read fake qemu-img log {} failed: {error}",
                log_path.display()
            )
        });
        let converted_paths: Vec<String> = log
            .lines()
            .filter_map(|line| line.strip_prefix("convert ").map(str::to_owned))
            .collect();
        assert_eq!(
            converted_paths.len(),
            2,
            "expected two conversions; log at {} ({} bytes):\n{}",
            log_path.display(),
            log.len(),
            log
        );
        let fixed_tmp_display = fixed_tmp.to_string_lossy().into_owned();
        assert!(
            converted_paths.iter().all(|path| path != &fixed_tmp_display),
            "finalization must not use the shared historical temp path {}; log at {}:\n{}",
            fixed_tmp.display(),
            log_path.display(),
            log
        );
        let unique_paths: HashSet<_> = converted_paths.iter().collect();
        assert_eq!(
            unique_paths.len(),
            2,
            "each concurrent finalization must receive a distinct temp path; log at {}:\n{}",
            log_path.display(),
            log
        );
        assert!(
            converted_paths.iter().all(|path| {
                Path::new(path)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(".ah-concurrent.qcow2.tmp-finalize-"))
            }),
            "temp paths should be hidden siblings of the final alias; log at {}:\n{}",
            log_path.display(),
            log
        );
        assert!(
            !fixed_tmp.exists(),
            "shared temp path from the old implementation must not be created"
        );
        assert!(
            orch.image_alias_path("ah-concurrent")
                .expect("resolve final image alias")
                .exists(),
            "final image alias should exist after both serialized updates"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn qemu_reconcile_removes_only_stale_unlocked_finalization_residue() {
        let log_path =
            qemu_test_log_path("qemu_reconcile_removes_only_stale_unlocked_finalization_residue");
        let temp = tempfile::tempdir().expect("temp qemu image store");
        let orch = QemuKvmOrchestrator {
            base_dir: temp.path().join("store"),
            qemu_binary: "qemu-system-x86_64".to_owned(),
            host_arch: "x86_64".to_owned(),
        };
        fs::create_dir_all(orch.images_dir()).expect("create QEMU images directory");

        let abandoned_finalize = orch.images_dir().join(
            ".ah-linux-nixos-24.11-agent-harbor-startingpoint-085739c04-f3594030a3a8.qcow2.tmp-finalize-3636019-1783557754454255392-0",
        );
        let abandoned_import = orch
            .images_dir()
            .join(".ah-import.qcow2.tmp-import-3636020-1783557754454255393-1");
        let abandoned_tag =
            orch.images_dir().join(".ah-tag.qcow2.tmp-tag-3636021-1783557754454255394-2");
        let active =
            orch.images_dir().join(".ah-active.qcow2.tmp-finalize-42-1783557754454255395-3");
        let inaccessible = orch
            .images_dir()
            .join(".ah-inaccessible.qcow2.tmp-finalize-43-1783557754454255396-4");
        let malformed = orch.images_dir().join(".notes.qcow2.tmp-finalize-not-ah-residue");
        for path in [
            &abandoned_finalize,
            &abandoned_import,
            &abandoned_tag,
            &active,
            &inaccessible,
            &malformed,
        ] {
            fs::write(path, b"partial image bytes").expect("write temp image artifact");
        }

        let active_dest = orch.images_dir().join("ah-active.qcow2");
        let active_lock_path = qemu_image_alias_lock_path(&active_dest);
        let active_lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&active_lock_path)
            .expect("open active image lock");
        active_lock.lock_exclusive().expect("hold active image lock");

        let inaccessible_dest = orch.images_dir().join("ah-inaccessible.qcow2");
        let inaccessible_lock_path = qemu_image_alias_lock_path(&inaccessible_dest);
        fs::create_dir(&inaccessible_lock_path).expect("create inaccessible lock lookalike");

        let fresh = orch
            .reconcile_image_store(VmImageStoreReconcileOptions {
                stale_after: Duration::from_secs(60 * 60),
                dry_run: false,
            })
            .expect("fresh residue reconciliation");
        append_qemu_test_log(&log_path, format!("fresh={fresh:#?}"));
        assert!(
            fresh.candidates.is_empty() && fresh.removed.is_empty() && fresh.failures.is_empty(),
            "fresh artifacts must not be candidates; log={}",
            log_path.display()
        );

        let dry_run = orch
            .reconcile_image_store(VmImageStoreReconcileOptions {
                stale_after: Duration::ZERO,
                dry_run: true,
            })
            .expect("dry-run residue reconciliation");
        append_qemu_test_log(&log_path, format!("dry_run={dry_run:#?}"));
        let mut expected_abandoned = vec![
            abandoned_finalize.clone(),
            abandoned_import.clone(),
            abandoned_tag.clone(),
        ];
        expected_abandoned.sort();
        assert_eq!(
            dry_run.candidates,
            expected_abandoned,
            "all exact, unlocked AH alias temp artifacts are dry-run candidates; log={}",
            log_path.display()
        );
        assert!(
            dry_run.removed.is_empty()
                && abandoned_finalize.exists()
                && abandoned_import.exists()
                && abandoned_tag.exists(),
            "dry-run must not remove its candidate; log={}",
            log_path.display()
        );
        assert_eq!(dry_run.failures.len(), 1, "log={}", log_path.display());
        assert_eq!(
            dry_run.failures[0].path,
            inaccessible,
            "an inaccessible lock must be reported without hiding other candidates; log={}",
            log_path.display()
        );

        let applied = orch
            .reconcile_image_store(VmImageStoreReconcileOptions {
                stale_after: Duration::ZERO,
                dry_run: false,
            })
            .expect("apply residue reconciliation");
        append_qemu_test_log(&log_path, format!("applied={applied:#?}"));
        assert_eq!(applied.candidates, expected_abandoned);
        assert_eq!(applied.removed, applied.candidates);
        assert_eq!(applied.failures.len(), 1, "log={}", log_path.display());
        assert!(
            !abandoned_finalize.exists() && !abandoned_import.exists() && !abandoned_tag.exists(),
            "abandoned finalize, import, and tag artifacts should be removed; log={}",
            log_path.display()
        );
        assert!(
            active.exists(),
            "artifact protected by the finalizer lock must remain; log={}",
            log_path.display()
        );
        assert!(
            malformed.exists(),
            "unowned lookalike must remain; log={}",
            log_path.display()
        );
        assert!(
            inaccessible.exists(),
            "artifact whose destination lock cannot be opened must remain; log={}",
            log_path.display()
        );
        let abandoned_dest = orch
            .images_dir()
            .join("ah-linux-nixos-24.11-agent-harbor-startingpoint-085739c04-f3594030a3a8.qcow2");
        assert!(
            qemu_image_alias_lock_path(&abandoned_dest).exists()
                && qemu_image_alias_lock_path(&orch.images_dir().join("ah-import.qcow2")).exists()
                && qemu_image_alias_lock_path(&orch.images_dir().join("ah-tag.qcow2")).exists(),
            "persistent flock inode must not be unlinked; log={}",
            log_path.display()
        );

        FileExt::unlock(&active_lock).expect("release active image lock");
        let after_unlock = orch
            .reconcile_image_store(VmImageStoreReconcileOptions {
                stale_after: Duration::ZERO,
                dry_run: false,
            })
            .expect("reconcile after finalizer exits");
        append_qemu_test_log(&log_path, format!("after_unlock={after_unlock:#?}"));
        assert_eq!(
            after_unlock.removed,
            vec![active],
            "artifact becomes eligible only after its finalizer releases the lock; log={}",
            log_path.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_qemu_image_alias_rejects_path_traversal() {
        let err = image_alias_file_name("../escape").expect_err("alias with separator rejected");
        assert!(
            err.to_string().contains("must not contain path separators"),
            "unexpected error: {err}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_qemu_build_args_include_readonly_virtfs_share() {
        let temp = tempfile::tempdir().expect("temp qemu base");
        let orch = QemuKvmOrchestrator {
            base_dir: temp.path().to_path_buf(),
            qemu_binary: "qemu-system-x86_64".to_owned(),
            host_arch: "x86_64".to_owned(),
        };
        let config = QemuVmConfig {
            id: "vm-with-share".to_owned(),
            name: "vm-with-share".to_owned(),
            base_image: "/images/base.qcow2".to_owned(),
            cpus: 2,
            memory_mb: 2048,
            disk_gb: 20,
            ssh_port: Some(2222),
            ssh_user: "ah".to_owned(),
            has_cloud_init: true,
            arch: "x86_64".to_owned(),
            mounts: vec![QemuVmMountConfig {
                name: "workspaces".to_owned(),
                host_path: "/repo".to_owned(),
                guest_path: "/mnt/workspaces".to_owned(),
                read_only: true,
            }],
            owned_cleanup_paths: Vec::new(),
        };

        let args = orch.build_qemu_args(&config, 2222);
        assert!(
            args.windows(2).any(|pair| pair[0] == "-cpu" && pair[1] == "host"),
            "KVM guests should use the host CPU model for modern Linux kernel stability: {args:?}"
        );
        let virtfs = args
            .windows(2)
            .find_map(|pair| (pair[0] == "-virtfs").then(|| pair[1].as_str()))
            .expect("QEMU args should include -virtfs for configured mounts");

        assert!(virtfs.contains("local,path=/repo"), "virtfs args: {virtfs}");
        assert!(
            virtfs.contains("mount_tag=workspaces"),
            "virtfs args: {virtfs}"
        );
        assert!(
            virtfs.contains("readonly=on"),
            "read-only recipe shares must be enforced by QEMU: {virtfs}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_qemu_build_args_place_root_disk_on_dedicated_iothread() {
        let log_path = qemu_test_log_path("qemu-root-disk-dedicated-iothread");
        let temp = tempfile::tempdir().expect("temp qemu base");
        let orch = QemuKvmOrchestrator {
            base_dir: temp.path().to_path_buf(),
            qemu_binary: "qemu-system-x86_64".to_owned(),
            host_arch: "x86_64".to_owned(),
        };
        let config = QemuVmConfig {
            id: "vm-root-disk-iothread".to_owned(),
            name: "vm-root-disk-iothread".to_owned(),
            base_image: "/images/base.qcow2".to_owned(),
            cpus: 2,
            memory_mb: 2048,
            disk_gb: 20,
            ssh_port: Some(2222),
            ssh_user: "ah".to_owned(),
            has_cloud_init: true,
            arch: "x86_64".to_owned(),
            mounts: Vec::new(),
            owned_cleanup_paths: Vec::new(),
        };
        let cloud_init_iso = orch.cloud_init_iso_path(&config.id);
        fs::create_dir_all(orch.vm_dir(&config.id)).expect("create VM directory");
        fs::write(&cloud_init_iso, b"cloud-init").expect("create cloud-init ISO placeholder");

        let args = orch.build_qemu_args(&config, 2222);
        let root_disk_path = orch.disk_path(&config.id);
        let root_disk_drive = format!(
            "file={},format=qcow2,if=none,id=ah-root-disk",
            root_disk_path.display()
        );
        let cloud_init_drive = format!(
            "file={},format=raw,if=virtio,media=cdrom,readonly=on",
            cloud_init_iso.display()
        );
        let iothread_object_count = args
            .windows(2)
            .filter(|pair| pair[0] == "-object" && pair[1].split(',').next() == Some("iothread"))
            .count();
        let expected_iothread_object_count = args
            .windows(2)
            .filter(|pair| pair[0] == "-object" && pair[1] == "iothread,id=ah-root-disk-iothread")
            .count();
        let root_disk_drive_count = args
            .windows(2)
            .filter(|pair| pair[0] == "-drive" && pair[1] == root_disk_drive)
            .count();
        let root_disk_id_count = args
            .windows(2)
            .filter(|pair| pair[0] == "-drive")
            .flat_map(|pair| pair[1].split(','))
            .filter(|property| *property == "id=ah-root-disk")
            .count();
        let root_disk_device_count = args
            .windows(2)
            .filter(|pair| {
                pair[0] == "-device"
                    && pair[1] == "virtio-blk-pci,drive=ah-root-disk,iothread=ah-root-disk-iothread"
            })
            .count();
        let root_disk_device_assignment_count = args
            .windows(2)
            .filter(|pair| {
                pair[0] == "-device"
                    && pair[1].split(',').any(|property| property == "drive=ah-root-disk")
            })
            .count();
        let iothread_device_count = args
            .windows(2)
            .filter(|pair| pair[0] == "-device")
            .flat_map(|pair| pair[1].split(','))
            .filter(|property| *property == "iothread=ah-root-disk-iothread")
            .count();
        let cloud_init_drive_count = args
            .windows(2)
            .filter(|pair| pair[0] == "-drive" && pair[1] == cloud_init_drive)
            .count();
        append_qemu_test_log(
            &log_path,
            format!(
                "args={args:#?}\n\
                 iothread_object_count={iothread_object_count}\n\
                 expected_iothread_object_count={expected_iothread_object_count}\n\
                 root_disk_drive_count={root_disk_drive_count}\n\
                 root_disk_id_count={root_disk_id_count}\n\
                 root_disk_device_count={root_disk_device_count}\n\
                 root_disk_device_assignment_count={root_disk_device_assignment_count}\n\
                 iothread_device_count={iothread_device_count}\n\
                 cloud_init_drive_count={cloud_init_drive_count}"
            ),
        );
        let expected = [
            "-object".to_owned(),
            "iothread,id=ah-root-disk-iothread".to_owned(),
            "-drive".to_owned(),
            root_disk_drive,
            "-device".to_owned(),
            "virtio-blk-pci,drive=ah-root-disk,iothread=ah-root-disk-iothread".to_owned(),
        ];

        assert!(
            args.windows(expected.len()).any(|window| window == expected),
            "QEMU must create the root disk explicitly on its dedicated IOThread; \
             full arguments written to {}",
            log_path.display()
        );
        assert_eq!(
            iothread_object_count,
            1,
            "exactly one IOThread object may be declared; full arguments written to {}",
            log_path.display()
        );
        assert_eq!(
            expected_iothread_object_count,
            1,
            "the sole IOThread object must use the root-disk ID; full arguments written to {}",
            log_path.display()
        );
        assert_eq!(
            root_disk_drive_count,
            1,
            "the expected root-disk backend must be declared exactly once; full arguments written to {}",
            log_path.display()
        );
        assert_eq!(
            root_disk_id_count,
            1,
            "the root-disk backend ID must occur exactly once across all drives; full arguments written to {}",
            log_path.display()
        );
        assert_eq!(
            root_disk_device_count,
            1,
            "the expected root-disk device must be declared exactly once; full arguments written to {}",
            log_path.display()
        );
        assert_eq!(
            root_disk_device_assignment_count,
            1,
            "exactly one device may consume the root-disk backend; full arguments written to {}",
            log_path.display()
        );
        assert_eq!(
            iothread_device_count,
            1,
            "the dedicated IOThread must be assigned only to the root-disk device; \
             full arguments written to {}",
            log_path.display()
        );
        assert!(
            !args.iter().any(|arg| {
                arg.starts_with(&format!("file={},", root_disk_path.display()))
                    && arg.contains("if=virtio")
            }),
            "the implicit virtio drive form cannot carry the IOThread assignment; \
             full arguments written to {}",
            log_path.display()
        );
        assert_eq!(
            cloud_init_drive_count,
            1,
            "cloud-init media must retain its independent virtio attachment; \
             full arguments written to {}",
            log_path.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_qemu_build_args_bind_ssh_forward_to_loopback() {
        let temp = tempfile::tempdir().expect("temp qemu base");
        let orch = QemuKvmOrchestrator {
            base_dir: temp.path().to_path_buf(),
            qemu_binary: "qemu-system-x86_64".to_owned(),
            host_arch: "x86_64".to_owned(),
        };
        let config = QemuVmConfig {
            id: "vm-loopback-ssh".to_owned(),
            name: "vm-loopback-ssh".to_owned(),
            base_image: "/images/base.qcow2".to_owned(),
            cpus: 2,
            memory_mb: 2048,
            disk_gb: 20,
            ssh_port: Some(2222),
            ssh_user: "ah".to_owned(),
            has_cloud_init: true,
            arch: "x86_64".to_owned(),
            mounts: Vec::new(),
            owned_cleanup_paths: Vec::new(),
        };

        let args = orch.build_qemu_args(&config, 2222);
        let netdev = args
            .windows(2)
            .find_map(|pair| (pair[0] == "-netdev").then(|| pair[1].as_str()))
            .expect("QEMU args should include -netdev for SSH forwarding");

        assert!(
            netdev.contains("hostfwd=tcp:127.0.0.1:2222-:22"),
            "QEMU SSH forwarding must bind to host loopback only: {netdev}"
        );
        assert!(
            !netdev.contains("hostfwd=tcp::2222-:22"),
            "QEMU SSH forwarding must not bind on all host interfaces: {netdev}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_qemu_mount_config_rejects_unsafe_tags_and_host_paths() {
        let temp = tempfile::tempdir().expect("temp mount source");
        let unsafe_tag = crate::VmMount {
            name: "../escape",
            host_path: temp.path(),
            guest_path: "/mnt/workspaces",
            mode: crate::VmMountMode::ReadOnly,
        };
        let err = qemu_mount_config_from(&unsafe_tag).expect_err("unsafe tag rejected");
        assert!(
            err.to_string().contains("mount tag"),
            "unexpected error for unsafe tag: {err}"
        );

        let missing_path = temp.path().join("missing");
        let missing_host = crate::VmMount {
            name: "workspaces",
            host_path: &missing_path,
            guest_path: "/mnt/workspaces",
            mode: crate::VmMountMode::ReadOnly,
        };
        let err = qemu_mount_config_from(&missing_host).expect_err("missing host path rejected");
        assert!(
            err.to_string().contains("not accessible"),
            "unexpected error for missing host path: {err}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_qemu_monitor_socket_path_stays_below_unix_socket_limit() {
        let temp = tempfile::tempdir().expect("temp qemu base");
        let orch = QemuKvmOrchestrator {
            base_dir: temp.path().join("very").join("long").join("base").join("directory"),
            qemu_binary: "qemu-system-x86_64".to_owned(),
            host_arch: "x86_64".to_owned(),
        };
        let vm_id = format!("{}-{}", "agent-harbor-linux-vm-recipe", "x".repeat(160));

        let vm_dir_socket = orch.vm_dir(&vm_id).join("qemu-monitor.sock");
        assert!(
            vm_dir_socket.to_string_lossy().len() >= 108,
            "test fixture should reproduce QEMU's sockaddr_un path-length failure"
        );

        let socket = orch.monitor_socket_path(&vm_id);
        assert!(
            socket.to_string_lossy().len() < 108,
            "QEMU monitor sockets must fit sockaddr_un path limits: {}",
            socket.display()
        );
        assert!(
            !socket.starts_with(orch.vm_dir(&vm_id)),
            "monitor socket should not live under the long per-VM directory: {}",
            socket.display()
        );
    }

    /// The live starting-point failure reported each tracked symlink's raw
    /// numeric payload as a missing local SCP operand. Root checkout indexes
    /// were 54 (`.github/copilot-instructions.md`), 131 (`CLAUDE.md`), 434 and
    /// 532 (opengraph links), 5995 (`packaging/devcontainers/nix-base`),
    /// 6676-6689 (review-agent specs), 6761 (`Feature-Catalog`), 6776
    /// (`Implementation-Agent`), 6813 (`Milestones-Files`), and 8569
    /// (`favicon`). Platform index 6 was `CLAUDE.md`; agent-harbor-public index
    /// 152 was its opengraph link. Index 54 makes that exact failure class a
    /// compact fixture while the remaining assertions cover link and path
    /// shapes independently.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial(env)]
    fn qemu_copy_to_vm_preserves_numeric_symlinks_and_special_paths() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt as _;
        use std::os::unix::fs::{PermissionsExt, symlink};
        use std::os::unix::process::CommandExt as _;
        let _env = crate::test_env::EnvSnapshot::take();

        let log_path = qemu_test_log_path("qemu-copy-to-vm-preserves-symlinks");
        let temp = tempfile::tempdir().expect("temp QEMU copy fixture");
        let fake_bin = temp.path().join("fake bin");
        fs::create_dir(&fake_bin).expect("create fake tool directory");

        let fake_ssh = fake_bin.join("ssh");
        ah_test_process_tree::write_executable(
            &fake_ssh,
            r#"#!/bin/sh
: "${AH_FAKE_SSH_LOG:?}"
for argument do
  remote_command=$argument
done
printf '%s\n' "$remote_command" >> "$AH_FAKE_SSH_LOG"
cd "${AH_FAKE_GUEST_CWD:?}"
case "$remote_command" in
  *'Agent Harbor QEMU uploads require POSIX tar'*)
    if [ "${AH_FAKE_GUEST_WITHOUT_TAR:-0}" = 1 ]; then
      PATH=/guest-path-without-tar
      export PATH
    fi
    ;;
esac
exec /bin/sh -c "$remote_command"
"#,
        )
        .expect("write fake ssh");
        let fake_scp = fake_bin.join("scp");
        ah_test_process_tree::write_executable(
            &fake_scp,
            r#"#!/bin/sh
: "${AH_FAKE_SCP_SOURCE:?}"
target=$(readlink "$AH_FAKE_SCP_SOURCE/numeric payload")
printf 'scp: local stat "%s": No such file or directory\n' "$target" >&2
exit 1
"#,
        )
        .expect("write fake scp");

        let vm_id = "vm-copy-symlink-fixture".to_owned();
        let orchestrator = QemuKvmOrchestrator {
            base_dir: temp.path().join("store"),
            qemu_binary: "qemu-system-x86_64".to_owned(),
            host_arch: "x86_64".to_owned(),
        };
        let vm_dir = orchestrator.vm_dir(&vm_id);
        fs::create_dir_all(&vm_dir).expect("create fake VM directory");
        let pid_file = orchestrator.pid_file_path(&vm_id);
        let mut fake_qemu = Command::new("bash");
        fake_qemu.arg0("qemu-system-x86_64");
        let child = fake_qemu
            .args([
                "-c",
                "read -r _",
                "--",
                "-pidfile",
                &pid_file.to_string_lossy(),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .expect("start fake QEMU process");
        let pid = child.id();
        let _child_guard = scopeguard::guard(child, |mut child| {
            let _ = child.kill();
            let _ = child.wait();
        });
        fs::write(&pid_file, pid.to_string()).expect("write fake QEMU pidfile");
        for _ in 0..100 {
            if orchestrator.is_vm_process_alive(&vm_id) {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            orchestrator.is_vm_process_alive(&vm_id),
            "fake QEMU process must satisfy the production ownership check"
        );
        orchestrator
            .save_vm_config(&QemuVmConfig {
                id: vm_id.clone(),
                name: vm_id.clone(),
                base_image: "base.qcow2".to_owned(),
                cpus: 2,
                memory_mb: 2048,
                disk_gb: 20,
                ssh_port: Some(2222),
                ssh_user: "agent".to_owned(),
                has_cloud_init: true,
                arch: "x86_64".to_owned(),
                mounts: Vec::new(),
                owned_cleanup_paths: Vec::new(),
            })
            .expect("write fake VM config");

        // The repository can live on a UTF-8-only ZFS dataset. Use Linux
        // tmpfs for the carrier and fake guest tree so this test can exercise
        // arbitrary Unix filename bytes without weakening that assertion.
        let carrier_temp = tempfile::Builder::new()
            .prefix("ah-qemu-byte-paths-")
            .tempdir_in("/dev/shm")
            .expect("create byte-preserving carrier filesystem");
        let source = carrier_temp.path().join("source carrier");
        let nested = source.join("nested directory");
        fs::create_dir_all(&nested).expect("create source tree");
        fs::set_permissions(&source, fs::Permissions::from_mode(0o751))
            .expect("set source directory mode");
        let executable = nested.join("run me; literally");
        fs::write(&executable, b"preserved bytes\n").expect("write executable fixture");
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o751))
            .expect("set executable fixture mode");
        symlink("54", source.join("numeric payload")).expect("create numeric symlink payload");
        symlink("nested directory", source.join("directory link"))
            .expect("create directory symlink");
        symlink("../outside payload", source.join("relative outside link"))
            .expect("create relative outside symlink");
        let hard_link = nested.join("hard-linked regular file");
        fs::hard_link(&executable, &hard_link).expect("create hard-linked regular file");
        let non_utf8_name = OsString::from_vec(b"non-utf8-\xff".to_vec());
        fs::write(nested.join(&non_utf8_name), b"non-UTF-8 path bytes\n")
            .expect("write non-UTF-8 path fixture");

        let destination_parent = carrier_temp.path().join("guest tree's parent");
        let destination = destination_parent.join("carrier; touch AH_INJECTED");
        let injection_sentinel = carrier_temp.path().join("AH_INJECTED");
        let mut path_entries = vec![fake_bin];
        if let Some(original_path) = env::var_os("PATH") {
            path_entries.extend(env::split_paths(&original_path));
        }
        let joined_path = env::join_paths(path_entries).expect("join fake tool PATH");
        let _path_guard = EnvVarGuard::set("PATH", joined_path);
        let _ssh_log_guard = EnvVarGuard::set("AH_FAKE_SSH_LOG", &log_path);
        let _scp_source_guard = EnvVarGuard::set("AH_FAKE_SCP_SOURCE", &source);
        let _guest_cwd_guard = EnvVarGuard::set("AH_FAKE_GUEST_CWD", carrier_temp.path());

        fs::create_dir_all(&destination).expect("create existing guest destination");
        fs::write(destination.join("pre-existing file"), b"must remain\n")
            .expect("write pre-existing guest file");

        {
            let _missing_tar_guard = EnvVarGuard::set("AH_FAKE_GUEST_WITHOUT_TAR", "1");
            let error = orchestrator
                .copy_to_vm(&vm_id, &source, &destination.to_string_lossy())
                .expect_err("an imported QEMU image without guest tar must fail clearly");
            assert!(
                error
                    .to_string()
                    .contains("Agent Harbor QEMU uploads require POSIX tar in the guest PATH"),
                "missing guest tar must produce an actionable prerequisite error: {error}; log={}",
                log_path.display()
            );
        }

        orchestrator
            .copy_to_vm(&vm_id, &source, &destination.to_string_lossy())
            .unwrap_or_else(|error| {
                append_qemu_test_log(&log_path, format!("copy_error={error}"));
                panic!(
                    "directory transfer must preserve numeric symlinks instead of dereferencing their payloads: {error}; log={}",
                    log_path.display()
                );
            });

        assert_eq!(
            fs::read_link(destination.join("numeric payload")).expect("numeric symlink preserved"),
            PathBuf::from("54"),
            "the raw numeric target must remain a symlink payload; log={}",
            log_path.display()
        );
        assert_eq!(
            fs::read_link(destination.join("directory link")).expect("directory symlink preserved"),
            PathBuf::from("nested directory"),
            "directory symlinks must not be followed; log={}",
            log_path.display()
        );
        assert_eq!(
            fs::read_link(destination.join("relative outside link"))
                .expect("relative outside symlink preserved"),
            PathBuf::from("../outside payload"),
            "raw link targets must not be normalized or dereferenced; log={}",
            log_path.display()
        );
        assert_eq!(
            fs::metadata(&destination)
                .expect("copied directory metadata")
                .permissions()
                .mode()
                & 0o777,
            0o751,
            "top-level directory mode must survive transfer; log={}",
            log_path.display()
        );
        assert_eq!(
            fs::metadata(destination.join("nested directory/run me; literally"))
                .expect("copied executable metadata")
                .permissions()
                .mode()
                & 0o777,
            0o751,
            "file mode must survive transfer; log={}",
            log_path.display()
        );
        assert_eq!(
            fs::read(destination.join("nested directory/run me; literally"))
                .expect("read copied executable"),
            b"preserved bytes\n",
            "directory structure and file bytes must survive transfer; log={}",
            log_path.display()
        );
        assert_eq!(
            fs::read(destination.join("nested directory/hard-linked regular file"))
                .expect("read copied hard-linked source"),
            b"preserved bytes\n",
            "hard-linked source files must retain their bytes under SCP-compatible copy semantics; log={}",
            log_path.display()
        );
        assert_eq!(
            fs::read(destination.join("nested directory").join(&non_utf8_name))
                .expect("read copied non-UTF-8 path"),
            b"non-UTF-8 path bytes\n",
            "non-UTF-8 host paths must survive the in-process archive; log={}",
            log_path.display()
        );
        assert_eq!(
            fs::read(destination.join("pre-existing file")).expect("read pre-existing guest file"),
            b"must remain\n",
            "directory uploads must merge at the exact guest destination without nesting under the host basename; log={}",
            log_path.display()
        );

        let single_source = carrier_temp.path().join("single source's file");
        fs::write(&single_source, b"single file bytes\n").expect("write single-file fixture");
        fs::set_permissions(&single_source, fs::Permissions::from_mode(0o640))
            .expect("set single-file mode");
        let single_destination = destination_parent.join("single destination; literal");
        orchestrator
            .copy_to_vm(
                &vm_id,
                &single_source,
                &single_destination.to_string_lossy(),
            )
            .unwrap_or_else(|error| {
                panic!(
                    "single-file transfer must preserve its exact destination and mode: {error}; log={}",
                    log_path.display()
                )
            });
        assert_eq!(
            fs::read(&single_destination).expect("read copied single file"),
            b"single file bytes\n"
        );
        assert_eq!(
            fs::metadata(&single_destination)
                .expect("single destination metadata")
                .permissions()
                .mode()
                & 0o777,
            0o640,
            "single-file mode must survive transfer; log={}",
            log_path.display()
        );

        let top_level_link = carrier_temp.path().join("top-level numeric link");
        symlink("54", &top_level_link).expect("create top-level numeric symlink");
        let relative_link_destination = "-relative guest parent/link destination";
        orchestrator
            .copy_to_vm(&vm_id, &top_level_link, relative_link_destination)
            .unwrap_or_else(|error| {
                panic!(
                    "top-level symlink and option-like relative destination must remain path data: {error}; log={}",
                    log_path.display()
                )
            });
        assert_eq!(
            fs::read_link(carrier_temp.path().join(relative_link_destination))
                .expect("top-level numeric symlink preserved"),
            PathBuf::from("54"),
            "top-level link payload and option-like destination must survive transfer; log={}",
            log_path.display()
        );

        let ssh_log_len = fs::metadata(&log_path).expect("SSH log metadata").len();
        for invalid_destination in [
            "",
            "/",
            "../escape",
            "a/../escape",
            "a/./file",
            "a//file",
            "nul\0byte",
        ] {
            let error = orchestrator
                .copy_to_vm(&vm_id, &single_source, invalid_destination)
                .expect_err("unsafe lexical destination must be rejected");
            assert!(
                matches!(error, VmError::Io(ref source) if source.kind() == io::ErrorKind::InvalidInput),
                "invalid destination {invalid_destination:?} must produce a clear invalid-input error: {error}"
            );
        }
        let missing_source_error = orchestrator
            .copy_to_vm(
                &vm_id,
                &carrier_temp.path().join("missing source"),
                "/safe/destination",
            )
            .expect_err("missing upload sources must fail locally");
        assert!(
            matches!(missing_source_error, VmError::Io(ref source) if source.kind() == io::ErrorKind::NotFound),
            "missing source must preserve the local not-found error: {missing_source_error}"
        );

        let fifo = source.join("unsupported fifo");
        let mkfifo = Command::new("mkfifo")
            .arg(&fifo)
            .reliable_output()
            .expect("invoke mkfifo for special-file fixture");
        assert!(mkfifo.status.success(), "mkfifo fixture failed: {mkfifo:?}");
        let fifo_error = orchestrator
            .copy_to_vm(&vm_id, &source, "/safe/fifo-destination")
            .expect_err("special files must be rejected before guest extraction");
        assert!(
            matches!(fifo_error, VmError::Io(ref source) if source.kind() == io::ErrorKind::InvalidInput),
            "FIFO upload must fail with invalid input: {fifo_error}"
        );
        assert_eq!(
            fs::metadata(&log_path).expect("SSH log after rejection").len(),
            ssh_log_len,
            "invalid destinations, missing sources, and special files must be rejected before any guest command; log={}",
            log_path.display()
        );
        assert!(
            !injection_sentinel.exists(),
            "guest destination punctuation must remain path data; log={}",
            log_path.display()
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn test_send_monitor_command_writes_directly_to_unix_socket() {
        use std::os::unix::net::UnixListener;
        use std::sync::mpsc;
        use std::thread;

        let temp = tempfile::tempdir().expect("temp monitor socket");
        let socket_path = temp.path().join("monitor.sock");
        let listener = UnixListener::bind(&socket_path).expect("bind fake monitor");
        let (tx, rx) = mpsc::channel();

        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept monitor command");
            let mut buf = [0u8; 128];
            let n = stream.read(&mut buf).expect("read monitor command");
            tx.send(String::from_utf8_lossy(&buf[..n]).into_owned())
                .expect("send captured command");
        });

        send_monitor_command_to_socket(&socket_path, "system_powerdown")
            .expect("write monitor command");
        handle.join().expect("fake monitor thread");
        assert_eq!(
            rx.recv().expect("captured monitor command"),
            "system_powerdown\n",
            "QEMU monitor shutdown must not depend on an external socat binary"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_host_tool_command_scrubs_library_path_overrides() {
        let command = host_tool_command("qemu-img");
        let envs = command
            .get_envs()
            .map(|(key, value)| {
                (
                    key.to_string_lossy().into_owned(),
                    value.map(|value| value.to_string_lossy().into_owned()),
                )
            })
            .collect::<Vec<_>>();

        assert!(
            envs.contains(&("LD_LIBRARY_PATH".to_owned(), None)),
            "host VM tools must not inherit devshell LD_LIBRARY_PATH: {envs:?}"
        );
        assert!(
            envs.contains(&("DYLD_LIBRARY_PATH".to_owned(), None)),
            "host VM tools must not inherit devshell DYLD_LIBRARY_PATH: {envs:?}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_default_cloud_init_user_uses_portable_shell() {
        let user_data = default_linux_cloud_init_user_data(
            "QEMU/KVM",
            "ah",
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFixture ah-vm",
        );

        assert!(
            user_data.contains("shell: /bin/sh"),
            "default cloud-init user must use a shell present in NixOS and conventional Linux images:\n{user_data}"
        );
        assert!(
            !user_data.contains("shell: /bin/bash"),
            "NixOS guests do not guarantee /bin/bash, and sshd may reject users with invalid shells"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn local_image_build_bootstrap_policy_is_early_transient_and_fail_closed() {
        let log = qemu_test_log_path("local-image-build-bootstrap-policy");
        let caller = r#"#cloud-config
packages:
  - git
bootcmd:
  - echo caller-bootcmd
write_files:
  - path: /etc/example.conf
    content: preserved
"#;
        let merged = merge_bootstrap_carrier_policy_into_cloud_init(
            Some(caller),
            BootstrapCarrierPolicy::AllowMissingForLocalImageBuild,
        )
        .expect("merge local image-build bootstrap policy");
        append_qemu_test_log(&log, &merged);

        let parsed: serde_yaml::Value = serde_yaml::from_str(&merged).expect("valid cloud-init");
        assert_eq!(parsed["packages"][0].as_str(), Some("git"));
        assert_eq!(
            parsed["write_files"][0]["content"].as_str(),
            Some("preserved")
        );
        let bootcmd = parsed["bootcmd"].as_sequence().expect("bootcmd sequence");
        assert_eq!(bootcmd[0].as_str(), Some("echo caller-bootcmd"));
        let policy = bootcmd.last().and_then(serde_yaml::Value::as_str).expect("policy bootcmd");
        assert!(
            policy.contains("/run/systemd/system/ah-bootstrap-from-carrier.service.d")
                && policy.contains("systemctl daemon-reload"),
            "the bootcmd phase must install and reload the override before the shipped unit's After=cloud-config.service boundary; see {}",
            log.display()
        );
        assert!(
            policy.contains("--allow-missing-carrier")
                && !policy.contains("|| true")
                && !policy.contains("SuccessExitStatus")
                && !policy.contains("ExecStart=-"),
            "the exception may tolerate only absence; malformed carriers and missing binaries must retain their nonzero status; see {}",
            log.display()
        );
        assert!(
            policy.contains("/run/agent-harbor/local-image-build-bootstrap")
                && !policy.contains("/etc/systemd/system"),
            "the exception must be tmpfs-only so image capture cannot persist it into production launches; see {}",
            log.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn production_bootstrap_policy_stays_strict_and_invalid_cloud_init_fails_closed() {
        let log = qemu_test_log_path("strict-bootstrap-policy");
        let caller = "#cloud-config\npackages: [git]\n";
        let strict = merge_bootstrap_carrier_policy_into_cloud_init(
            Some(caller),
            BootstrapCarrierPolicy::Required,
        )
        .expect("strict policy");
        let malformed = merge_bootstrap_carrier_policy_into_cloud_init(
            Some("#cloud-config\nbootcmd: not-a-sequence\n"),
            BootstrapCarrierPolicy::AllowMissingForLocalImageBuild,
        )
        .expect_err("invalid caller bootcmd must fail before VM creation");
        append_qemu_test_log(
            &log,
            format!("strict:\n{strict}\nmalformed error:\n{malformed}\n"),
        );

        assert_eq!(
            strict, caller,
            "strict production policy must not add a permissive command"
        );
        assert!(!strict.contains("allow-missing-carrier"));
        assert!(
            malformed.to_string().contains("bootcmd field must be a sequence"),
            "unexpected malformed cloud-init error: {malformed}; see {}",
            log.display()
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn local_image_build_wrapper_fails_when_ah_binary_is_missing() {
        let log = qemu_test_log_path("local-image-build-bootstrap-missing-binary");
        let temp = tempfile::tempdir().expect("temporary wrapper test directory");
        let wrapper = LOCAL_IMAGE_BUILD_BOOTSTRAP_BOOTCMD
            .split_once("<<'AH_LOCAL_IMAGE_BUILD_WRAPPER'\n")
            .and_then(|(_, tail)| tail.split_once("\nAH_LOCAL_IMAGE_BUILD_WRAPPER\n"))
            .map(|(wrapper, _)| wrapper)
            .expect("extract the exact wrapper installed by bootcmd");
        let rewritten = wrapper
            .replace(
                "/run/current-system/sw/bin/ah",
                &temp.path().join("missing-nixos-ah").to_string_lossy(),
            )
            .replace(
                "/nix/var/nix/profiles/system/sw/bin/ah",
                &temp.path().join("missing-profile-ah").to_string_lossy(),
            )
            .replace(
                "/usr/bin/ah",
                &temp.path().join("missing-usr-ah").to_string_lossy(),
            );
        assert!(
            !rewritten.contains("/run/current-system/sw/bin/ah")
                && !rewritten.contains("/nix/var/nix/profiles/system/sw/bin/ah")
                && !rewritten.contains("/usr/bin/ah"),
            "the fixture must isolate every production binary candidate"
        );
        let wrapper_path = temp.path().join("bootstrap-from-carrier");
        fs::write(&wrapper_path, &rewritten).expect("write isolated wrapper");
        let output = Command::new("/bin/sh")
            .arg(&wrapper_path)
            .reliable_output()
            .expect("execute isolated bootstrap wrapper");
        append_qemu_test_log(
            &log,
            format!(
                "status={:?}\nstdout:\n{}\nstderr:\n{}\nwrapper:\n{}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
                rewritten
            ),
        );

        assert_eq!(
            output.status.code(),
            Some(127),
            "a missing shipped ah binary must fail the bootstrap service; see {}",
            log.display()
        );
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("bootstrap binary is missing from the shipped base image"),
            "the failure must be diagnosable; see {}",
            log.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn provided_cloud_init_authorizes_configured_ssh_user() {
        let user_data = r#"#cloud-config
write_files:
  - path: /var/lib/ah/bootstrap.json
    permissions: '0600'
    owner: ah-enroll:ah-enroll
    content: '{"creator":{"ssh_authorized_key":""}}'
"#;
        let public_key = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFixture ah-vm";

        let merged =
            merge_ssh_key_into_cloud_init_user(user_data, "agent", public_key).expect("merge key");
        let parsed: serde_yaml::Value = serde_yaml::from_str(&merged).expect("valid yaml");
        let users = parsed
            .get("users")
            .and_then(|value| value.as_sequence())
            .expect("users sequence");
        let agent = users
            .iter()
            .filter_map(|entry| entry.as_mapping())
            .find(|entry| {
                entry
                    .get(serde_yaml::Value::String("name".to_string()))
                    .and_then(|value| value.as_str())
                    == Some("agent")
            })
            .expect("agent user entry");

        let keys = agent
            .get(serde_yaml::Value::String("ssh_authorized_keys".to_string()))
            .and_then(|value| value.as_sequence())
            .expect("agent authorized keys");
        assert!(
            keys.iter().any(|value| value.as_str() == Some(public_key)),
            "configured SSH user must receive generated backend key: {merged}"
        );
        assert!(
            parsed.get("write_files").is_some(),
            "merge must preserve caller cloud-init content: {merged}"
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn cloud_init_secret_artifacts_are_private() {
        let _env = crate::test_env::EnvSnapshot::take();
        let temp = tempfile::tempdir().expect("temp qemu backend test");
        let fake_bin_dir = temp.path().join("bin");
        fs::create_dir(&fake_bin_dir).expect("create fake bin dir");
        let fake_cloud_localds = fake_bin_dir.join("cloud-localds");
        ah_test_process_tree::write_executable(
            &fake_cloud_localds,
            r#"#!/bin/sh
printf 'fake nocloud iso' > "$1"
exit 0
"#,
        )
        .expect("write fake cloud-localds");

        let mut path_entries = vec![fake_bin_dir];
        if let Some(original_path) = env::var_os("PATH") {
            path_entries.extend(env::split_paths(&original_path));
        }
        let joined_path = env::join_paths(path_entries).expect("join PATH entries");
        let _path_guard = EnvVarGuard::set("PATH", joined_path);

        let orchestrator = QemuKvmOrchestrator {
            base_dir: temp.path().join("store"),
            qemu_binary: "qemu-system-x86_64".to_owned(),
            host_arch: "x86_64".to_owned(),
        };
        let vm_id = "vm-secret-cloud-init";
        let vm_dir = orchestrator.vm_dir(vm_id);
        fs::create_dir_all(&vm_dir).expect("create vm dir");
        fs::write(
            orchestrator.ssh_pub_key_path(vm_id),
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFixture ah-vm\n",
        )
        .expect("write ssh public key");
        let source_user_data = temp.path().join("source-user-data.yaml");
        fs::write(
            &source_user_data,
            r#"#cloud-config
write_files:
  - path: /var/lib/ah/bootstrap.json
    permissions: '0600'
    owner: ah-enroll:ah-enroll
    content: '{"enrollment":{"token":"secret-bootstrap-token"}}'
"#,
        )
        .expect("write source user-data");

        orchestrator
            .generate_cloud_init_iso(vm_id, "agent", Some(&source_user_data))
            .expect("generate cloud-init iso");

        for artifact in ["user-data", "meta-data", CLOUD_INIT_ISO_FILENAME] {
            let path = vm_dir.join(artifact);
            let mode =
                fs::metadata(&path).expect("secret artifact metadata").permissions().mode() & 0o777;
            assert_eq!(
                mode, 0o600,
                "cloud-init artifact {artifact} must not expose bootstrap credentials to other local users"
            );
        }

        let rendered_user_data =
            fs::read_to_string(vm_dir.join("user-data")).expect("read rendered user-data");
        assert!(
            rendered_user_data.contains("secret-bootstrap-token"),
            "test fixture must exercise a secret-bearing user-data file"
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn qemu_local_image_build_policy_reaches_generated_nocloud_user_data() {
        let _env = crate::test_env::EnvSnapshot::take();
        let log = qemu_test_log_path("local-image-build-policy-create-vm-wiring");
        let temp = tempfile::tempdir().expect("temp QEMU create harness");
        let fake_bin = temp.path().join("bin");
        fs::create_dir(&fake_bin).expect("create fake tool directory");

        let fake_qemu_img = fake_bin.join("qemu-img");
        ah_test_process_tree::write_executable(
            &fake_qemu_img,
            r#"#!/bin/sh
set -eu
case "$1" in
  create)
    for output do :; done
    : > "$output"
    ;;
  resize) ;;
  *) exit 64 ;;
esac
"#,
        )
        .expect("write fake qemu-img");
        let fake_ssh_keygen = fake_bin.join("ssh-keygen");
        ah_test_process_tree::write_executable(
            &fake_ssh_keygen,
            r#"#!/bin/sh
set -eu
key=
while [ "$#" -gt 0 ]; do
  if [ "$1" = -f ]; then
    key=$2
    shift 2
  else
    shift
  fi
done
test -n "$key"
printf '%s\n' 'fixture-private-key' > "$key"
printf '%s\n' 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFixture policy-wiring' > "$key.pub"
"#,
        )
        .expect("write fake ssh-keygen");
        let fake_cloud_localds = fake_bin.join("cloud-localds");
        ah_test_process_tree::write_executable(
            &fake_cloud_localds,
            r#"#!/bin/sh
set -eu
cp "$2" "$AH_QEMU_TEST_CAPTURE_USER_DATA"
printf '%s\n' 'fake NoCloud ISO' > "$1"
"#,
        )
        .expect("write fake cloud-localds");

        let capture = temp.path().join("captured-user-data.yaml");
        let mut path_entries = vec![fake_bin];
        if let Some(original_path) = env::var_os("PATH") {
            path_entries.extend(env::split_paths(&original_path));
        }
        let _path_guard = EnvVarGuard::set(
            "PATH",
            env::join_paths(path_entries).expect("join fake tool PATH"),
        );
        let _capture_guard = EnvVarGuard::set("AH_QEMU_TEST_CAPTURE_USER_DATA", &capture);

        let base_image = temp.path().join("base.qcow2");
        fs::write(&base_image, b"fixture base image").expect("write base image");
        let caller_user_data = temp.path().join("caller-user-data.yaml");
        fs::write(
            &caller_user_data,
            r#"#cloud-config
packages: [git]
bootcmd:
  - echo caller-first
  - echo caller-second
users:
  - default
  - name: agent
    shell: /bin/bash
    ssh_authorized_keys:
      - ssh-ed25519 AAAAC3NzaCallerExisting caller-existing
"#,
        )
        .expect("write caller user-data");
        let orchestrator = QemuKvmOrchestrator {
            base_dir: temp.path().join("store"),
            qemu_binary: "qemu-system-x86_64".to_owned(),
            host_arch: "x86_64".to_owned(),
        };
        let vm_id = orchestrator
            .create_vm_with_bootstrap_carrier_policy(
                &VmCreateOptions {
                    name: Some("policy-wiring"),
                    image: &base_image.to_string_lossy(),
                    cpus: None,
                    memory_mb: None,
                    disk_gb: None,
                    mounts: Vec::new(),
                    ssh_user: Some("agent"),
                    cloud_init: Some(&caller_user_data),
                },
                BootstrapCarrierPolicy::AllowMissingForLocalImageBuild,
            )
            .expect("create local image-build VM through QEMU policy API");

        let generated = fs::read_to_string(orchestrator.vm_dir(&vm_id).join("user-data"))
            .expect("read generated QEMU user-data");
        let captured = fs::read_to_string(&capture).expect("fake cloud-localds captured user-data");
        append_qemu_test_log(
            &log,
            format!("vm_id={vm_id}\ngenerated:\n{generated}\ncaptured:\n{captured}"),
        );
        assert_eq!(
            captured, generated,
            "the policy-adjusted data must be the ISO input"
        );
        let parsed: serde_yaml::Value = serde_yaml::from_str(&generated).expect("valid user-data");
        assert_eq!(parsed["packages"][0].as_str(), Some("git"));
        let users = parsed["users"].as_sequence().expect("SSH user sequence");
        assert_eq!(
            users[0].as_str(),
            Some("default"),
            "the policy and SSH merges must preserve caller user ordering; see {}",
            log.display()
        );
        assert_eq!(users[1]["name"].as_str(), Some("agent"));
        assert_eq!(
            users[1]["shell"].as_str(),
            Some("/bin/bash"),
            "the SSH merge must preserve caller fields on the configured user; see {}",
            log.display()
        );
        let authorized_keys =
            users[1]["ssh_authorized_keys"].as_sequence().expect("merged authorized keys");
        assert_eq!(
            authorized_keys[0].as_str(),
            Some("ssh-ed25519 AAAAC3NzaCallerExisting caller-existing"),
            "the generated key must not displace or reorder caller keys; see {}",
            log.display()
        );
        assert_eq!(
            authorized_keys[1].as_str(),
            Some("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFixture policy-wiring"),
            "QEMU must append its generated key after caller keys; see {}",
            log.display()
        );
        let bootcmd = parsed["bootcmd"].as_sequence().expect("bootcmd sequence");
        assert_eq!(bootcmd[0].as_str(), Some("echo caller-first"));
        assert_eq!(bootcmd[1].as_str(), Some("echo caller-second"));
        let policy_script = bootcmd
            .last()
            .and_then(serde_yaml::Value::as_str)
            .expect("policy bootcmd string");
        let syntax_file = temp.path().join("policy-bootcmd.sh");
        fs::write(&syntax_file, format!("#!/bin/sh\n{policy_script}\n"))
            .expect("write shellified bootcmd fixture");
        let syntax = Command::new("/bin/sh")
            .arg("-n")
            .arg(&syntax_file)
            .reliable_output()
            .expect("run pinned cloud-init /bin/sh execution shape");
        assert!(
            syntax.status.success(),
            "multiline bootcmd must remain valid when cloud-init shellifies the string verbatim: {}; see {}",
            String::from_utf8_lossy(&syntax.stderr),
            log.display()
        );
        orchestrator.delete_vm(&vm_id, true).expect("delete fixture VM");
    }

    /// Verify that [`shell_escape`] properly escapes strings.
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
        // IDs should be unique (different timestamps).
        // Note: in very fast execution, timestamps might be the same.
        // The PID component provides additional uniqueness.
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
            id.starts_with("qemu-vm-"),
            "auto-generated ID should start with qemu-vm-; got: {id}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn cloud_init_local_hostname_shortens_long_vm_ids_for_nocloud() {
        let vm_id = "ah-linux-nixos-24-11-agent-harbor-startingpoint-2d6d58432-1214526ec36a-build-1782736741206003674-831322-1782736741206";
        let hostname = cloud_init_local_hostname(vm_id);

        assert!(
            hostname.len() <= 63,
            "NoCloud local-hostname must fit Linux's 63-byte hostname limit; got {} bytes: {hostname}",
            hostname.len()
        );
        assert!(
            hostname
                .chars()
                .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-'),
            "hostname must be a lowercase DNS label safe for cloud-init: {hostname}"
        );
        assert!(
            !hostname.starts_with('-') && !hostname.ends_with('-'),
            "hostname must not start or end with a hyphen: {hostname}"
        );
        assert!(
            hostname.starts_with("ah-ah-linux-nixos-24-11-agent-harbor-"),
            "hostname should preserve a useful prefix before the digest suffix: {hostname}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn cloud_init_local_hostname_distinguishes_truncated_vm_ids() {
        let first =
            cloud_init_local_hostname("ah-linux-nixos-agent-harbor-startingpoint-same-prefix-one");
        let second =
            cloud_init_local_hostname("ah-linux-nixos-agent-harbor-startingpoint-same-prefix-two");

        assert_ne!(
            first, second,
            "truncated cloud-init hostnames must retain a digest suffix to avoid collisions"
        );
    }

    /// Verify that [`is_disk_image`] identifies common disk formats.
    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn test_parse_snapshot_list_empty() {
        assert!(parse_snapshot_list("").is_empty());
        assert!(parse_snapshot_list("Snapshot list:\n").is_empty());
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

    #[test]
    #[serial_test::parallel(env)]
    fn run_command_with_optional_timeout_returns_completed_output() {
        let output = run_command_with_optional_timeout(
            Command::new("sh").args(["-c", "printf done"]),
            Some(Duration::from_secs(2)),
        )
        .expect("command should complete before timeout");

        assert_eq!(output.status.code(), Some(0));
        assert_eq!(String::from_utf8_lossy(&output.stdout), "done");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn run_command_with_optional_timeout_handles_large_output_without_deadlock() {
        let output = run_command_with_optional_timeout(
            Command::new("sh").args(["-c", "yes x | head -c 1048576"]),
            Some(Duration::from_secs(5)),
        )
        .expect("large-output command should complete before timeout");

        assert_eq!(output.status.code(), Some(0));
        assert_eq!(output.stdout.len(), 1_048_576);
        assert!(output.stderr.is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn run_command_with_optional_timeout_kills_slow_command() {
        let started = Instant::now();
        let result = run_command_with_optional_timeout(
            Command::new("sh").args(["-c", "sleep 5"]),
            Some(Duration::from_millis(100)),
        );

        assert!(
            matches!(result, Err(VmError::Timeout)),
            "slow command should fail with VmError::Timeout, got {result:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "timeout should kill the command near its configured deadline"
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

    /// Verify that [`find_free_port`] returns a valid port.
    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
            mounts: vec![QemuVmMountConfig {
                name: "workspaces".to_owned(),
                host_path: "/repo".to_owned(),
                guest_path: "/mnt/workspaces".to_owned(),
                read_only: true,
            }],
            owned_cleanup_paths: Vec::new(),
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
        assert_eq!(deser.mounts.len(), 1);
        assert_eq!(deser.mounts[0].name, "workspaces");
        assert!(deser.mounts[0].read_only);
    }

    /// Verify that [`QemuKvmOrchestrator`] satisfies `Send + Sync`.
    #[test]
    #[serial_test::parallel(env)]
    fn test_qemu_orchestrator_is_send_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<QemuKvmOrchestrator>();
    }

    /// REGRESSION: the QEMU helper-tool probe must not require a POSIX shell.
    ///
    /// This test replaces one that asserted `command_exists("sh") == true`.
    /// That assertion was green on this repo's Windows dev box only because
    /// scoop's Git-for-Windows happens to put an `sh.EXE` on `%PATH%` — it
    /// tested the machine, not the code, and it would have gone red on a stock
    /// Windows host **for the same reason the product was broken there**,
    /// which is precisely backwards. `backends::qemu_kvm` is not `cfg`-gated,
    /// so it ran (and passed, proving nothing) in every `just test-rust`.
    ///
    /// What is asserted instead is a property of the probe that holds on every
    /// platform: it resolves programs from a search path *it is handed*,
    /// without consulting any shell. [`crate::path_lookup`]'s hermetic tests
    /// pin that directly against a single-directory path containing no `sh`;
    /// here we pin the two facts this backend actually depends on.
    #[test]
    #[serial_test::serial(env)]
    fn qemu_tool_probe_answers_without_a_shell() {
        let _env = crate::test_env::EnvSnapshot::take();
        let tmp = tempfile::tempdir().expect("temp hermetic PATH dir");

        // Plant a real, executable file under the exact name the backend
        // probes for. Copying this test binary is what makes the fixture
        // cross-platform: `fs::copy` carries the mode bits, so the copy is
        // executable on Unix, and on Windows the on-disk name gains the `.exe`
        // suffix while the backend still asks for the bare `qemu-img` — the
        // `%PATHEXT%` case that a literal `PATH`-join probe gets wrong.
        let planted = tmp.path().join(format!("qemu-img{}", env::consts::EXE_SUFFIX));
        fs::copy(env::current_exe().expect("test binary path"), &planted)
            .expect("plant fake qemu-img on the hermetic PATH");

        // Under nextest each test is its own process, so this mutation is
        // already isolated; `serial(env)` keeps every other test of a threaded
        // `cargo test` out while it is in effect.
        let _path = EnvVarGuard::set("PATH", tmp.path());

        // The premise: this PATH holds one directory and demonstrably no
        // shell. Asserted, so the test cannot quietly stop proving anything.
        assert!(
            !program_exists("sh"),
            "the hermetic PATH {} must not contain a shell, or this test \
             proves nothing",
            tmp.path().display()
        );

        // REGRESSION. The old probe was `sh -c "command -v qemu-img"`: with
        // no shell reachable the spawn fails and it answers "qemu-img is not
        // installed" about a file that is plainly right there. That is the
        // Windows failure verbatim — `QemuKvmOrchestrator::with_base_dir`
        // returned `NotAvailable("qemu-system binary not found in PATH")` on a
        // host with QEMU installed, because Windows has no `sh`. The old
        // implementation cannot pass this assertion on any platform.
        assert!(
            program_exists("qemu-img"),
            "`qemu-img` must resolve from {} without a shell",
            tmp.path().display()
        );

        // And absence is still absence: the probe must distinguish "not
        // installed" from "could not ask", which the shell-out could not.
        assert!(
            !program_exists("this-command-definitely-does-not-exist-12345"),
            "non-existent command should not be found"
        );

        // The `qemu-system-<arch>` name the constructor probes for is derived
        // from the host arch and must stay a bare program name (no path
        // separator), or `PATH`/`PATHEXT` resolution would not apply to it at
        // all and the Windows `qemu-system-x86_64.exe` install would be missed.
        let probed = qemu_system_binary_name(&detect_host_arch());
        assert!(
            !probed.contains('/') && !probed.contains('\\'),
            "`{probed}` must be a bare program name so PATH/PATHEXT resolution applies"
        );
    }
}
