// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Core types and trait definition for VM orchestration.
//!
//! This module contains the [`VmOrchestrator`] trait and all supporting types
//! needed to interact with virtual machine backends.

use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Identifiers
// ---------------------------------------------------------------------------

/// Opaque VM identifier.
///
/// Implementations may encode native IDs internally (e.g., Lima instance names,
/// QEMU process PIDs, VirtualBox UUIDs). Callers should treat this as an opaque
/// handle returned by [`VmOrchestrator::create_vm`] and passed to subsequent
/// operations.
pub type VmId = String;

/// Open a regular alias lock file without following a symbolic link.
///
/// Image stores are writable by the invoking user, so stale or malicious
/// symbolic links must not redirect lock acquisition outside the store. The
/// post-open metadata check also rejects non-regular filesystem objects.
pub(crate) fn open_alias_lock_file(path: &Path) -> Result<fs::File, VmError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(VmError::OperationFailed(format!(
                "image alias lock path must not be a symbolic link: {}",
                path.display()
            )));
        }
        Ok(metadata) if !metadata.file_type().is_file() => {
            return Err(VmError::OperationFailed(format!(
                "image alias lock path is not a regular file: {}",
                path.display()
            )));
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(VmError::Io(error)),
    }

    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }

    let file = options.open(path).map_err(VmError::Io)?;
    if !file.metadata().map_err(VmError::Io)?.file_type().is_file() {
        return Err(VmError::OperationFailed(format!(
            "image alias lock path is not a regular file: {}",
            path.display()
        )));
    }
    Ok(file)
}

/// Flush a staged artifact's contents to stable storage before publication.
///
/// The staging file is closed by the time this runs, so the barrier needs a
/// fresh handle. Unix `fsync(2)` accepts any descriptor, so a read-only open is
/// the least-privilege choice there. Windows implements the barrier with
/// `FlushFileBuffers`, which documents that "the handle must have the
/// GENERIC_WRITE access right" and fails a read-only handle with
/// `ERROR_ACCESS_DENIED` (os error 5) — a pure durability barrier is a *write*
/// operation on Windows. Requesting write access there is therefore required
/// for the flush to happen at all; the alternative (skipping the sync) would
/// silently drop the durability guarantee that the alias transaction rests on.
///
/// See <https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-flushfilebuffers>.
pub(crate) fn sync_staged_artifact(staged: &Path) -> io::Result<()> {
    #[cfg(not(windows))]
    let file = fs::File::open(staged)?;
    #[cfg(windows)]
    let file = fs::OpenOptions::new().read(true).write(true).open(staged)?;
    file.sync_all()
}

/// Rename a staged artifact into place and durably commit the directory entry.
///
/// Opening the parent before the rename keeps failures such as an inaccessible
/// image-store directory on the pre-commit side of the transaction. On Unix,
/// syncing only the staged file is insufficient: the rename itself can be lost
/// after a successful return unless the containing directory is also synced.
/// A directory-sync failure is reported separately because the complete new
/// artifact is already visible by then and cannot truthfully be rolled back.
pub(crate) fn durable_rename(staged: &Path, destination: &Path) -> Result<(), VmError> {
    // Validated on EVERY platform: a destination with no parent directory is a
    // caller error regardless of whether we go on to sync that directory. Only
    // the sync itself is unix-only, so bind the result with a leading
    // underscore rather than gating the check — gating it would silently drop
    // the validation on Windows, and `#[allow(unused)]` would hide a future
    // regression here.
    let _parent = destination.parent().ok_or_else(|| {
        VmError::OperationFailed(format!(
            "image alias has no parent directory: {}",
            destination.display()
        ))
    })?;

    #[cfg(unix)]
    let parent_dir = std::fs::File::open(_parent).map_err(VmError::Io)?;

    #[cfg(unix)]
    return durable_rename_with_parent_sync(staged, destination, || parent_dir.sync_all());

    #[cfg(not(unix))]
    durable_rename_with_parent_sync(staged, destination, || Ok(()))
}

fn durable_rename_with_parent_sync<F>(
    staged: &Path,
    destination: &Path,
    sync_parent: F,
) -> Result<(), VmError>
where
    F: FnOnce() -> io::Result<()>,
{
    fs::rename(staged, destination).map_err(VmError::Io)?;
    sync_parent().map_err(|source| {
        VmError::publication_durability_unknown(destination.to_path_buf(), source)
    })
}

/// Marker file proving that a host directory was created solely as a
/// temporary VM mount context and may be removed with its owning VM.
pub const VM_OWNED_CLEANUP_MARKER_FILE: &str = ".ah-vm-owned-context";

/// Durable ownership decoded from a recipe VM share-context marker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VmOwnedCleanupRegistration {
    /// Orchestrator responsible for determining whether the VM still exists.
    pub orchestrator_id: String,
    /// Provider-native VM identifier.
    pub vm_id: VmId,
    /// Provider-visible VM name, which must also be the context basename.
    pub vm_name: String,
    /// Unguessable token binding the marker to its watchdog registration.
    pub ownership_token: String,
}

/// Render the exact marker content used to bind a temporary host directory to
/// an orchestrator, VM id, provider-visible name, and unguessable build token.
pub fn vm_owned_cleanup_marker(
    orchestrator_id: &str,
    vm_id: &str,
    vm_name: &str,
    ownership_token: &str,
) -> String {
    format!(
        "agent-harbor-vm-owned-context/v2\norchestrator={orchestrator_id}\nvm_id={vm_id}\nvm_name={vm_name}\ntoken={ownership_token}\n"
    )
}

/// Parse a marker only when every field is present and its canonical rendering
/// exactly matches the input. This rejects injected newlines and trailing data.
pub fn parse_vm_owned_cleanup_marker(contents: &str) -> Option<VmOwnedCleanupRegistration> {
    let mut lines = contents.lines();
    if lines.next()? != "agent-harbor-vm-owned-context/v2" {
        return None;
    }
    let orchestrator_id = lines.next()?.strip_prefix("orchestrator=")?;
    let vm_id = lines.next()?.strip_prefix("vm_id=")?;
    let vm_name = lines.next()?.strip_prefix("vm_name=")?;
    let ownership_token = lines.next()?.strip_prefix("token=")?;
    if lines.next().is_some()
        || orchestrator_id.is_empty()
        || vm_id.is_empty()
        || vm_name.is_empty()
        || ownership_token.len() != 64
        || !ownership_token
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return None;
    }
    if vm_owned_cleanup_marker(orchestrator_id, vm_id, vm_name, ownership_token) != contents {
        return None;
    }
    Some(VmOwnedCleanupRegistration {
        orchestrator_id: orchestrator_id.to_owned(),
        vm_id: vm_id.to_owned(),
        vm_name: vm_name.to_owned(),
        ownership_token: ownership_token.to_owned(),
    })
}

/// Render the one-shot sentinel written only after a failed build is
/// intentionally retained for inspection.
pub fn vm_cleanup_watchdog_retain_marker(vm_id: &str, ownership_token: &str) -> String {
    format!("agent-harbor-vm-cleanup-retain/v1\nvm_id={vm_id}\ntoken={ownership_token}\n")
}

/// Render the authenticated sentinel written when a recipe build has handed
/// off or removed its build VM through the normal lifecycle.
///
/// `preserve_vm` distinguishes providers whose finalized output remains the
/// build VM from the usual path where normal cleanup expects the VM to be
/// absent. A detached watchdog may exit immediately for the former, but must
/// keep its crash-cleanup responsibility if an expected deletion failed.
pub fn vm_cleanup_watchdog_completion_marker(
    vm_id: &str,
    ownership_token: &str,
    preserve_vm: bool,
) -> String {
    let disposition = if preserve_vm {
        "preserve"
    } else {
        "expect-absent"
    };
    format!(
        "agent-harbor-vm-cleanup-complete/v1\nvm_id={vm_id}\ntoken={ownership_token}\ndisposition={disposition}\n"
    )
}

// ---------------------------------------------------------------------------
// Data types
// ---------------------------------------------------------------------------

/// Snapshot of a VM's current metadata and status.
///
/// Returned by [`VmOrchestrator::get_vm`] and [`VmOrchestrator::list_vms`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VmInfo {
    /// The opaque identifier for this VM, as returned by
    /// [`VmOrchestrator::create_vm`].
    pub id: VmId,

    /// Human-readable name of the VM.
    pub name: String,

    /// Current lifecycle state of the VM.
    pub state: VmState,

    /// CPU architecture of the guest, if known (e.g., `"x86_64"`, `"aarch64"`).
    pub arch: Option<String>,

    /// Guest operating system, if known (e.g., `"linux"`, `"windows"`).
    pub os: Option<String>,

    /// SSH endpoint for connecting to the VM, if the VM is running and SSH is
    /// configured.
    pub ssh_endpoint: Option<SshEndpoint>,
}

/// Provider-reported image size metadata.
///
/// Backends do not all expose the same accounting model. `actual_bytes` is the
/// bytes consumed by the stored artifact where the backend can report that
/// value. `logical_bytes` is the virtual/uncompressed guest-visible size where
/// available.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VmImageSize {
    /// Actual bytes consumed by the backend artifact.
    pub actual_bytes: Option<u64>,

    /// Logical or virtual image size in bytes.
    pub logical_bytes: Option<u64>,
}

/// Options for reconciling backend-owned image-store residue.
///
/// Image stores can contain temporary artifacts that are intentionally hidden
/// from [`VmOrchestrator::list_images`]. Backends must use their native
/// synchronization mechanism before reporting or removing an artifact so an
/// in-progress image operation cannot race reconciliation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VmImageStoreReconcileOptions {
    /// Minimum artifact age before it is eligible for reconciliation.
    pub stale_after: Duration,

    /// Discover eligible artifacts without removing them.
    pub dry_run: bool,
}

/// Result of reconciling backend-owned image-store residue.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VmImageStoreReconcileReport {
    /// Stale artifacts that were safe to remove at inspection time.
    pub candidates: Vec<PathBuf>,

    /// Candidate artifacts removed by a non-dry-run reconciliation.
    pub removed: Vec<PathBuf>,

    /// Artifacts that could not be inspected or removed.
    ///
    /// Backends report per-artifact failures here so successful cleanup of
    /// other candidates is not lost when one directory entry is inaccessible.
    pub failures: Vec<VmImageStoreReconcileFailure>,
}

/// Failure encountered while reconciling one backend-owned image artifact.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VmImageStoreReconcileFailure {
    /// Artifact path whose inspection or removal failed.
    pub path: PathBuf,

    /// Human-readable backend error.
    pub error: String,
}

impl VmImageSize {
    /// Return `true` when the backend did not expose either size.
    pub fn is_empty(self) -> bool {
        self.actual_bytes.is_none() && self.logical_bytes.is_none()
    }
}

/// Lifecycle state of a virtual machine.
///
/// The valid state transitions depend on the backend, but the general flow is:
///
/// ```text
/// Stopped -> Starting -> Running -> Paused -> Running
///                            |                   |
///                            +-> Stopped <-------+
///                            |
///                            +-> Error
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum VmState {
    /// The VM exists but is not running.
    Stopped,

    /// The VM is in the process of booting.
    Starting,

    /// The VM is running and accepting commands.
    Running,

    /// The VM is suspended (memory preserved, vCPUs halted).
    Paused,

    /// The VM is in an error state and may require manual intervention.
    Error,
}

impl fmt::Display for VmState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VmState::Stopped => write!(f, "stopped"),
            VmState::Starting => write!(f, "starting"),
            VmState::Running => write!(f, "running"),
            VmState::Paused => write!(f, "paused"),
            VmState::Error => write!(f, "error"),
        }
    }
}

/// SSH connection details for reaching a VM.
///
/// Returned as part of [`VmInfo`] and by [`VmOrchestrator::ssh_endpoint`].
/// Callers can use these fields to construct an SSH command or configure an SSH
/// library.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SshEndpoint {
    /// Hostname or IP address of the SSH server.
    pub host: String,

    /// TCP port the SSH server listens on (typically 22, or a forwarded port on
    /// the host for NAT-based setups).
    pub port: u16,

    /// Username to authenticate as.
    pub user: String,

    /// Path to a private key file for authentication, if applicable.
    /// When `None`, the backend may rely on agent forwarding, password auth, or
    /// a default key location.
    pub identity_file: Option<PathBuf>,
}

/// Options for creating a new virtual machine.
///
/// Passed to [`VmOrchestrator::create_vm`]. Only `image` is required; all
/// other fields have sensible defaults determined by the backend.
///
/// # Lifetime
///
/// The `'a` lifetime allows callers to pass borrowed strings and paths without
/// allocating, which is convenient for CLI-driven one-shot operations.
#[derive(Clone, Debug)]
pub struct VmCreateOptions<'a> {
    /// Optional human-readable name for the VM. If `None`, the backend will
    /// generate a unique name.
    pub name: Option<&'a str>,

    /// Image name, path, or URL to use for the VM's root disk. This is the
    /// only required field. The interpretation is backend-specific:
    ///
    /// - **Lima**: An image alias or URL (e.g., `"ubuntu"`, `"https://..."`)
    /// - **QEMU**: Path to a QCOW2/raw image
    /// - **VirtualBox**: OVA/OVF path or import name
    pub image: &'a str,

    /// Number of virtual CPUs to allocate. `None` means use the backend's
    /// default.
    pub cpus: Option<u32>,

    /// Amount of RAM in megabytes. `None` means use the backend's default.
    pub memory_mb: Option<u32>,

    /// Root disk size in gigabytes. `None` means use the image's default size.
    pub disk_gb: Option<u32>,

    /// Host-to-guest directory mounts (shared folders / virtio-fs / 9p).
    pub mounts: Vec<VmMount<'a>>,

    /// SSH user the backend should use when connecting to the guest.
    ///
    /// `None` preserves the backend's default. Project VM recipes can set this
    /// for base images that already provide a dedicated automation user.
    pub ssh_user: Option<&'a str>,

    /// Path to a cloud-init user-data file for first-boot provisioning.
    /// Supports standard cloud-init YAML format.
    ///
    /// See <https://cloudinit.readthedocs.io/en/latest/reference/examples.html>
    pub cloud_init: Option<&'a Path>,
}

/// Policy for the Agent Harbor bootstrap carrier during VM creation.
///
/// Production VM launches require a valid carrier. The permissive variant is
/// deliberately narrow: it exists only for a local image builder booting an AH
/// base image before any task-specific enrollment payload exists. Backends
/// that cannot implement that exception before the guest bootstrap service
/// starts must reject it instead of silently weakening or ignoring it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BootstrapCarrierPolicy {
    /// Require a carrier and fail the guest bootstrap when it is absent or
    /// malformed. This is the default for every production and task launch.
    #[default]
    Required,

    /// Permit an absent carrier only while creating a local reusable image.
    /// A carrier that is present but malformed remains fatal.
    AllowMissingForLocalImageBuild,
}

/// Access mode for a [`VmMount`].
///
/// Determines whether the guest may write to the mounted directory. Backends
/// translate this to their native flag:
///
/// - **Tart**: `--dir <name>:<host_path>[:ro]` — `:ro` suffix when read-only.
/// - **libvirt/QEMU 9p**: `mount tag <name> with readonly=true|false`.
/// - **Hyper-V SMB**: SMB share with the right ACL set.
///
/// The third deliverable of M5 of `specs/Dev-VM-Sessions.md` requires
/// this distinction so credential mounts (which need to flow OAuth token
/// refreshes back to the host) can be writable while strictly-read-only
/// mounts (e.g. `~/.config/github-copilot/hosts.json`) stay read-only.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum VmMountMode {
    /// Guest may read but not write the mount. Maps to Tart's `:ro`.
    ReadOnly,

    /// Guest may read and write the mount. Writes propagate back to the
    /// host path. This is the default for credential mounts that need
    /// to persist OAuth refresh-token updates.
    ReadWrite,
}

impl VmMountMode {
    /// Convenience: `true` when the mode allows writes from the guest.
    pub fn is_writable(self) -> bool {
        matches!(self, VmMountMode::ReadWrite)
    }
}

/// A directory mount mapping a host path into the guest filesystem.
///
/// Used in [`VmCreateOptions::mounts`] to configure shared directories between
/// the host and the VM.
///
/// # Mount-tag conventions
///
/// `name` is the orchestrator-specific mount tag. For Tart on macOS guests it
/// becomes the directory under `/Volumes/My Shared Files/<name>`. For libvirt
/// it's the 9P mount tag passed to `mount -t 9p <name> <guest_path>`. For
/// Hyper-V it's the SMB share name. `guest_path` is the canonical mount point
/// inside the VM where the bootstrap chain (or backend driver) ultimately
/// surfaces the data; backends that cannot mount at an arbitrary in-guest
/// path (Tart) may ignore `guest_path` and rely on the in-VM bootstrap
/// machinery to normalise `/Volumes/My Shared Files/<name>` to `guest_path`.
#[derive(Clone, Debug)]
pub struct VmMount<'a> {
    /// Orchestrator-specific mount tag (Tart `--dir <name>:…`, 9p tag,
    /// SMB share name). Must be a stable, ASCII-only identifier. See the
    /// type-level docs for backend interpretation.
    pub name: &'a str,

    /// Path on the host to share with the guest.
    pub host_path: &'a Path,

    /// Canonical mount point inside the guest (e.g., `"/workspace"`). For
    /// backends like Tart that cannot mount at an arbitrary in-guest path,
    /// this is treated as advisory — the in-VM bootstrap normalises
    /// `name` → `guest_path` via symlinks at first boot.
    pub guest_path: &'a str,

    /// Access mode (ReadOnly / ReadWrite). See [`VmMountMode`].
    pub mode: VmMountMode,
}

/// Options for executing a command inside a running VM.
///
/// Passed to [`VmOrchestrator::exec`]. All fields are optional; an empty
/// `ExecOptions` runs the command in the default working directory as the
/// default user with no extra environment variables.
///
/// # Lifetime
///
/// The `'a` lifetime allows callers to pass borrowed strings without
/// allocating.
#[derive(Clone, Debug, Default)]
pub struct ExecOptions<'a> {
    /// Working directory for the command inside the VM. `None` means use the
    /// default (typically the user's home directory).
    pub cwd: Option<&'a str>,

    /// Additional environment variables to set for the command. These are
    /// merged with the VM's existing environment; they do not replace it.
    pub env: HashMap<&'a str, &'a str>,

    /// User to run the command as. `None` means use the default SSH user or
    /// the backend's default.
    pub user: Option<&'a str>,

    /// Optional wall-clock timeout for the command. `None` means use the
    /// backend's default behavior with no AH-imposed command deadline.
    pub timeout: Option<Duration>,
}

/// Result of executing a command inside a VM.
///
/// Returned by [`VmOrchestrator::exec`]. Contains the raw stdout and stderr
/// bytes so callers can handle arbitrary encodings.
#[derive(Clone, Debug)]
pub struct ExecResult {
    /// The exit code of the process. `0` conventionally indicates success.
    pub exit_code: i32,

    /// Raw standard output bytes captured from the command.
    pub stdout: Vec<u8>,

    /// Raw standard error bytes captured from the command.
    pub stderr: Vec<u8>,
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Details for an image alias that was published before its directory-sync
/// durability check failed.
#[derive(Debug)]
pub struct PublishedDurabilityUnknown {
    destination: PathBuf,
    source: io::Error,
}

impl PublishedDurabilityUnknown {
    /// Alias path at which the complete new image is already visible.
    pub fn destination(&self) -> &Path {
        &self.destination
    }

    /// Failure returned while syncing the containing directory.
    pub fn source_error(&self) -> &io::Error {
        &self.source
    }
}

impl fmt::Display for PublishedDurabilityUnknown {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "complete image alias at '{}' is already atomically published, but crash durability \
             is indeterminate: {}",
            self.destination.display(),
            self.source
        )
    }
}

impl std::error::Error for PublishedDurabilityUnknown {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

/// Error type for VM orchestration operations.
///
/// Each variant represents a distinct failure mode that callers can match on
/// for error handling. Post-publication durability failures retain the
/// [`VmError::Io`] variant for compatibility and can be distinguished with
/// [`VmError::as_publication_durability_unknown`].
#[derive(thiserror::Error, Debug)]
pub enum VmError {
    /// The orchestrator or a specific feature is not available on this system.
    /// The contained `&'static str` identifies the orchestrator or feature.
    #[error("orchestrator not available: {0}")]
    NotAvailable(&'static str),

    /// No VM with the given identifier exists.
    #[error("VM not found: {0}")]
    NotFound(String),

    /// A VM with the requested name or identifier already exists.
    #[error("VM already exists: {0}")]
    AlreadyExists(String),

    /// A backend operation failed. The contained string provides details from
    /// the underlying tool (e.g., `limactl` stderr).
    #[error("operation failed: {0}")]
    OperationFailed(String),

    /// An SSH connection to the VM could not be established.
    #[error("SSH connection failed: {0}")]
    SshFailed(String),

    /// The operation exceeded its timeout.
    #[error("timeout")]
    Timeout,

    /// An underlying I/O error occurred.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    /// The substrate adapter could not determine the operation's outcome
    /// and the daemon must treat the state as **unknown** and reconcile via
    /// the tagged `list` on the next opportunity. This mirrors the
    /// Cloud-VM-Adapter-Protocol exit code `47` ("state unknown — reconcile
    /// via `list`"): a reconciler that sees this from a per-lease probe does
    /// NOT take a destructive action; it defers to the next inventory pass.
    #[error("state unknown — reconcile via list: {0}")]
    StateUnknown(String),

    /// A catch-all for errors that don't fit other variants.
    #[error("other: {0}")]
    Other(String),
}

impl VmError {
    /// Build an I/O error that distinguishes a directory-sync failure after
    /// an atomic image publication from failures that occurred before it.
    pub fn publication_durability_unknown(destination: PathBuf, source: io::Error) -> Self {
        Self::Io(io::Error::new(
            source.kind(),
            PublishedDurabilityUnknown {
                destination,
                source,
            },
        ))
    }

    /// Return typed post-publication details when this error reports that a
    /// complete alias is visible but its crash durability is indeterminate.
    pub fn as_publication_durability_unknown(&self) -> Option<&PublishedDurabilityUnknown> {
        match self {
            Self::Io(error) => error.get_ref()?.downcast_ref(),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// Trait
// ---------------------------------------------------------------------------

/// Abstraction over a virtual machine backend.
///
/// Implementations wrap a specific hypervisor or orchestration tool
/// (Lima, QEMU/KVM, Hyper-V, VirtualBox, etc.) and expose a uniform
/// synchronous API for managing virtual machines.
///
/// # Object safety
///
/// The trait is object-safe and requires `Send + Sync`, so it can be used
/// behind `Box<dyn VmOrchestrator>` or `Arc<dyn VmOrchestrator>` for runtime
/// backend selection.
///
/// # Synchronous design
///
/// All methods are synchronous. Implementations are expected to internally
/// enforce timeouts and handle non-blocking I/O where necessary, keeping the
/// caller-facing API straightforward for CLI and TUI consumers.
///
/// # References
///
/// - [VM-Orchestration-Overview.md](https://github.com/agent-harbor/agent-harbor/blob/main/specs/VM-Orchestration/VM-Orchestration-Overview.md)
pub trait VmOrchestrator: Send + Sync {
    /// Return a short, machine-friendly identifier for this orchestrator.
    ///
    /// Examples: `"lima"`, `"qemu"`, `"hyperv"`, `"virtualbox"`.
    /// This value is used in configuration files and error messages.
    fn id(&self) -> &'static str;

    /// Return a human-readable display name for this orchestrator.
    ///
    /// Examples: `"Lima"`, `"QEMU/KVM"`, `"Hyper-V"`, `"VirtualBox"`.
    fn name(&self) -> &'static str;

    /// Return the host platforms this orchestrator supports.
    ///
    /// Each entry is a platform identifier such as `"macos"`, `"linux"`, or
    /// `"windows"`. The caller can compare these against the current platform
    /// to determine whether the orchestrator is applicable.
    fn supported_platforms(&self) -> &'static [&'static str];

    /// Check whether the orchestrator is installed and usable on this system.
    ///
    /// Implementations should verify that the required CLI tool or library is
    /// present and functional (e.g., `limactl` is in `$PATH`, the hypervisor
    /// kernel module is loaded).
    ///
    /// Returns `true` if the orchestrator is ready to use, `false` otherwise.
    fn is_available(&self) -> bool;

    /// List images available for creating VMs.
    ///
    /// The meaning of "image" is backend-specific: it may be an alias, a local
    /// file path, or a registry entry. The returned strings can be passed as
    /// the `image` field of [`VmCreateOptions`]. Implementations must return an
    /// error when provider inventory cannot be inspected completely; callers
    /// use a successful result as authoritative absence during garbage
    /// collection.
    fn list_images(&self) -> Result<Vec<String>, VmError>;

    /// Import a backend-native disk/image artifact under a local image alias.
    ///
    /// Backends with a native image store should copy or register `source` so
    /// later [`create_vm`](VmOrchestrator::create_vm) calls can use `alias` as
    /// their `image`. The default returns [`VmError::NotAvailable`] because
    /// not every backend exposes a sideload/import primitive.
    fn import_image(&self, source: &Path, alias: &str) -> Result<String, VmError> {
        let _ = (source, alias);
        Err(VmError::NotAvailable(self.id()))
    }

    /// Atomically import an image, replacing `alias` when it already exists.
    ///
    /// Implementations must stage the complete artifact outside the visible
    /// alias and publish it with one atomic alias update. Failures before that
    /// update must leave the previous alias unchanged and usable. A failure to
    /// sync the parent directory after publication must instead return
    /// an error classified by
    /// [`VmError::as_publication_durability_unknown`]: the complete new alias
    /// is already visible, but its persistence across a host crash is
    /// indeterminate. Backends that cannot provide these guarantees must
    /// retain this default instead of implementing replacement as delete
    /// followed by import.
    fn import_image_replacing(&self, source: &Path, alias: &str) -> Result<String, VmError> {
        let _ = (source, alias);
        Err(VmError::NotAvailable(self.id()))
    }

    /// Delete a backend-managed image from the local image store.
    ///
    /// This is intentionally separate from [`delete_vm`](Self::delete_vm):
    /// recipe retention policies and `ah vm gc` operate on finalized images,
    /// not on any temporary VM instances that happened to produce them.
    /// Backends that do not expose a local image deletion primitive keep the
    /// default [`VmError::NotAvailable`] implementation.
    fn delete_image(&self, image: &str) -> Result<(), VmError> {
        let _ = image;
        Err(VmError::NotAvailable(self.id()))
    }

    /// Reconcile stale temporary artifacts in the backend's image store.
    ///
    /// The default reports no residue. Implementations must limit discovery to
    /// artifacts whose naming and location prove backend ownership, enforce
    /// [`VmImageStoreReconcileOptions::stale_after`], and acquire the same
    /// native lock used by image mutation before reporting or deleting a
    /// candidate.
    fn reconcile_image_store(
        &self,
        options: VmImageStoreReconcileOptions,
    ) -> Result<VmImageStoreReconcileReport, VmError> {
        let _ = options;
        Ok(VmImageStoreReconcileReport::default())
    }

    /// Register a host directory that the provider must remove when `vm` is
    /// deleted.
    ///
    /// Implementations must persist the registration before returning, bind
    /// it to provider-owned VM metadata, and verify both the directory shape
    /// and [`VM_OWNED_CLEANUP_MARKER_FILE`] before recursive deletion. This is
    /// an optional capability because not every provider stores mutable local
    /// VM metadata; callers must retain an in-process cleanup fallback when
    /// [`VmError::NotAvailable`] is returned.
    fn register_vm_owned_cleanup_path(
        &self,
        vm: &VmId,
        path: &Path,
        ownership_token: &str,
    ) -> Result<(), VmError> {
        let _ = (vm, path, ownership_token);
        Err(VmError::NotAvailable(self.id()))
    }

    /// Create a new VM from an image.
    ///
    /// Returns the [`VmId`] of the newly created (but not yet started) VM.
    /// The caller must call [`start_vm`](VmOrchestrator::start_vm) to boot it.
    ///
    /// # Errors
    ///
    /// - [`VmError::AlreadyExists`] if a VM with the same name already exists.
    /// - [`VmError::NotFound`] if the specified image is not available.
    /// - [`VmError::OperationFailed`] for backend-specific creation failures.
    fn create_vm(&self, opts: &VmCreateOptions) -> Result<VmId, VmError>;

    /// Create a VM with an explicit bootstrap-carrier policy.
    ///
    /// Ordinary callers should use [`VmOrchestrator::create_vm`], which always
    /// retains the strict default. This separate method keeps the exceptional
    /// local image-build intent visible at its only call site and avoids adding
    /// a permissive field to every VM creation request. Backends must opt in to
    /// the permissive policy; the default implementation fails closed.
    fn create_vm_with_bootstrap_carrier_policy(
        &self,
        opts: &VmCreateOptions,
        policy: BootstrapCarrierPolicy,
    ) -> Result<VmId, VmError> {
        match policy {
            BootstrapCarrierPolicy::Required => self.create_vm(opts),
            BootstrapCarrierPolicy::AllowMissingForLocalImageBuild => Err(VmError::NotAvailable(
                "carrierless local image-build bootstrap",
            )),
        }
    }

    /// Start a stopped VM.
    ///
    /// This is a no-op if the VM is already running. The method returns when
    /// the VM has booted sufficiently for SSH access (if applicable).
    ///
    /// # Errors
    ///
    /// - [`VmError::NotFound`] if no VM with the given ID exists.
    /// - [`VmError::Timeout`] if the VM does not reach a running state within
    ///   the backend's timeout.
    fn start_vm(&self, vm: &VmId) -> Result<(), VmError>;

    /// Stop a running VM.
    ///
    /// When `force` is `false`, the backend sends an ACPI shutdown signal and
    /// waits for a graceful poweroff. When `force` is `true`, the VM is
    /// forcefully terminated (equivalent to pulling the power cord).
    ///
    /// # Errors
    ///
    /// - [`VmError::NotFound`] if no VM with the given ID exists.
    /// - [`VmError::Timeout`] if a graceful shutdown does not complete in time.
    fn stop_vm(&self, vm: &VmId, force: bool) -> Result<(), VmError>;

    /// Stop a running VM with a caller-specified graceful timeout budget.
    ///
    /// `graceful_timeout` applies only when `force` is `false`; forced stops
    /// use the backend's force-stop deadline. Backends that cannot override
    /// their native graceful timeout may keep the default implementation.
    fn stop_vm_with_timeout(
        &self,
        vm: &VmId,
        force: bool,
        graceful_timeout: Option<Duration>,
    ) -> Result<(), VmError> {
        let _ = graceful_timeout;
        self.stop_vm(vm, force)
    }

    /// Delete a VM and all its associated resources (disks, snapshots, config).
    ///
    /// When `force` is `true`, the VM is stopped first if it is running.
    /// When `force` is `false` and the VM is running, the implementation
    /// should return an error rather than stopping it implicitly.
    ///
    /// # Errors
    ///
    /// - [`VmError::NotFound`] if no VM with the given ID exists.
    /// - [`VmError::OperationFailed`] if the VM is running and `force` is
    ///   `false`.
    fn delete_vm(&self, vm: &VmId, force: bool) -> Result<(), VmError>;

    /// Copy backend-owned diagnostic files for a VM into `dest_dir`.
    ///
    /// Implementations should include non-secret artifacts that remain useful
    /// after the VM is deleted, such as boot logs and VM metadata. Private SSH
    /// keys, cloud-init user-data, bootstrap tokens, and other capability
    /// material must not be copied.
    ///
    /// The default returns `Ok(None)` for backends that do not expose local
    /// diagnostics.
    fn collect_diagnostics(&self, vm: &VmId, dest_dir: &Path) -> Result<Option<PathBuf>, VmError> {
        let _ = (vm, dest_dir);
        Ok(None)
    }

    /// Retrieve metadata and status for a single VM.
    ///
    /// # Errors
    ///
    /// - [`VmError::NotFound`] if no VM with the given ID exists.
    fn get_vm(&self, vm: &VmId) -> Result<VmInfo, VmError>;

    /// List all VMs managed by this orchestrator.
    ///
    /// Returns an empty vector if no VMs exist. The list includes VMs in all
    /// states (stopped, running, paused, error).
    fn list_vms(&self) -> Result<Vec<VmInfo>, VmError>;

    /// Return the backing image for a VM/container when the backend can expose it.
    ///
    /// Container-backed session executors may keep old starting-point images alive
    /// after they have stopped. Backends that do not have an image concept, or
    /// cannot report it cheaply, should keep the default `Ok(None)` behavior.
    fn vm_image(&self, vm: &VmId) -> Result<Option<String>, VmError> {
        let _ = vm;
        Ok(None)
    }

    /// Execute a command inside the VM and wait for it to complete.
    ///
    /// The `cmd` slice contains the program and its arguments (e.g.,
    /// `&["ls", "-la", "/"]`). The command is run via the backend's native
    /// exec mechanism (e.g., `lima shell`, SSH) with the settings from `opts`.
    ///
    /// # Errors
    ///
    /// - [`VmError::NotFound`] if no VM with the given ID exists.
    /// - [`VmError::SshFailed`] if the exec transport (usually SSH) fails.
    /// - [`VmError::Timeout`] if the command does not complete in time.
    fn exec(&self, vm: &VmId, cmd: &[&str], opts: &ExecOptions) -> Result<ExecResult, VmError>;

    /// Copy one or more files from the host to the VM.
    ///
    /// The `host_path` is a file or directory on the host. The `guest_path` is
    /// the destination path inside the VM. If `host_path` is a directory, its
    /// contents are copied recursively.
    ///
    /// # Errors
    ///
    /// - [`VmError::NotFound`] if no VM with the given ID exists.
    /// - [`VmError::SshFailed`] if the file transfer (usually SCP/SFTP) fails.
    /// - [`VmError::Io`] if a local I/O error occurs reading the source.
    fn copy_to_vm(&self, vm: &VmId, host_path: &Path, guest_path: &str) -> Result<(), VmError>;

    /// Copy one or more files from the VM to the host.
    ///
    /// The `guest_path` is a file or directory inside the VM. The `host_path`
    /// is the destination on the host. If `guest_path` is a directory, its
    /// contents are copied recursively.
    ///
    /// # Errors
    ///
    /// - [`VmError::NotFound`] if no VM with the given ID exists.
    /// - [`VmError::SshFailed`] if the file transfer (usually SCP/SFTP) fails.
    /// - [`VmError::Io`] if a local I/O error occurs writing the destination.
    fn copy_from_vm(&self, vm: &VmId, guest_path: &str, host_path: &Path) -> Result<(), VmError>;

    /// Get the SSH endpoint for direct SSH access to the VM.
    ///
    /// This is useful when callers need to establish their own SSH sessions
    /// rather than going through [`exec`](VmOrchestrator::exec).
    ///
    /// # Errors
    ///
    /// - [`VmError::NotFound`] if no VM with the given ID exists.
    /// - [`VmError::SshFailed`] if SSH is not configured or the VM is not
    ///   running.
    fn ssh_endpoint(&self, vm: &VmId) -> Result<SshEndpoint, VmError>;

    /// Take a named snapshot of the VM's current state.
    ///
    /// Returns an opaque snapshot identifier that can be passed to
    /// [`restore_snapshot`](VmOrchestrator::restore_snapshot).
    ///
    /// This is an optional capability. The default implementation returns
    /// [`VmError::NotAvailable`].
    ///
    /// # Errors
    ///
    /// - [`VmError::NotAvailable`] if the backend does not support snapshots.
    /// - [`VmError::NotFound`] if no VM with the given ID exists.
    fn snapshot(&self, vm: &VmId, name: &str) -> Result<String, VmError> {
        let _ = (vm, name);
        Err(VmError::NotAvailable(self.id()))
    }

    /// Restore a VM to a previously taken snapshot.
    ///
    /// This is an optional capability. The default implementation returns
    /// [`VmError::NotAvailable`].
    ///
    /// # Errors
    ///
    /// - [`VmError::NotAvailable`] if the backend does not support snapshots.
    /// - [`VmError::NotFound`] if no VM or snapshot with the given ID exists.
    fn restore_snapshot(&self, vm: &VmId, snapshot: &str) -> Result<(), VmError> {
        let _ = (vm, snapshot);
        Err(VmError::NotAvailable(self.id()))
    }

    /// List all snapshots for a VM.
    ///
    /// Returns snapshot identifiers that can be passed to
    /// [`restore_snapshot`](VmOrchestrator::restore_snapshot).
    ///
    /// This is an optional capability. The default implementation returns
    /// [`VmError::NotAvailable`].
    ///
    /// # Errors
    ///
    /// - [`VmError::NotAvailable`] if the backend does not support snapshots.
    /// - [`VmError::NotFound`] if no VM with the given ID exists.
    fn list_snapshots(&self, vm: &VmId) -> Result<Vec<String>, VmError> {
        let _ = vm;
        Err(VmError::NotAvailable(self.id()))
    }

    // -----------------------------------------------------------------------
    // Baseline / per-gate-reset lifecycle (M17)
    // -----------------------------------------------------------------------

    /// Provision the *session-scoped* baseline for this backend.
    ///
    /// This is the first half of the **two-tier reset lifecycle** defined by
    /// the Nim `vm-harness` reference (see [`VM-Harness-Design.md`]). It is
    /// invoked **once per session** and is responsible for any work that
    /// should not be repeated for every per-gate reset, such as:
    ///
    /// - Pulling a golden OCI image into a local cache (Tart).
    /// - Verifying a pre-built golden VM bundle is registered with the
    ///   hypervisor (UTM).
    /// - Asserting that a rootfs tarball is present on disk (WSL).
    /// - Reaping stale ephemeral VMs from prior aborted sessions.
    ///
    /// The `source_image` parameter, when `Some`, overrides the backend's
    /// default baseline source (image name, bundle name, tarball path).
    ///
    /// Backends that do not differentiate between session-scoped provisioning
    /// and per-gate reset (such as Lima/QEMU/Hyper-V in their current
    /// `create_vm`-based shape) can leave the default implementation in
    /// place, which is a no-op returning `Ok(())`. They participate in the
    /// per-gate-reset contract via [`revert_to_baseline`] instead.
    ///
    /// # Errors
    ///
    /// - [`VmError::OperationFailed`] if the baseline source is missing or
    ///   the underlying pull/clone fails.
    /// - [`VmError::NotAvailable`] if the backend is not usable on this host.
    ///
    /// [`VM-Harness-Design.md`]: https://github.com/metacraft-labs/reprobuild-specs/blob/main/VM-Harness-Design.md
    fn provision_baseline(&self, source_image: Option<&str>) -> Result<(), VmError> {
        let _ = source_image;
        Ok(())
    }

    /// Revert to a fresh ephemeral VM cloned from the baseline.
    ///
    /// This is the second half of the two-tier reset lifecycle and is
    /// invoked **once per gate / test boundary**. The returned [`VmId`]
    /// identifies a freshly created ephemeral VM whose state matches the
    /// baseline exactly, with no residue from previous gates.
    ///
    /// Backends that surface this via the classic `create_vm` /
    /// `start_vm` shape (Lima, QEMU/KVM, Hyper-V) get a sensible default
    /// implementation: it calls `create_vm` with the supplied options and
    /// then `start_vm`. Backends with a native clone-and-boot primitive
    /// (Tart, UTM, WSL) override this method directly so they can hit the
    /// design's per-gate wall-clock target (≤30s for Tart, ≤20s for UTM,
    /// ≤45s for WSL re-import) without an intermediate `create_vm` step.
    ///
    /// The `baseline_name` is a human-readable label propagated into the
    /// VM's metadata for tracing (e.g. `"phase-5"`, `"posix"`). The
    /// `create_opts` carry the same information as for
    /// [`create_vm`](VmOrchestrator::create_vm).
    ///
    /// # Errors
    ///
    /// - [`VmError::OperationFailed`] if the clone or boot fails.
    /// - [`VmError::Timeout`] if the VM does not become ready in time.
    fn revert_to_baseline(
        &self,
        baseline_name: &str,
        create_opts: &VmCreateOptions,
    ) -> Result<VmId, VmError> {
        let _ = baseline_name;
        let vm = self.create_vm(create_opts)?;
        self.start_vm(&vm)?;
        Ok(vm)
    }

    // -----------------------------------------------------------------------
    // Project VM Recipes (SC4) extension hooks
    //
    // These default to [`VmError::NotAvailable`] so backends that don't
    // implement them keep working for non-recipe paths. The
    // `ah-vm-recipe::RecipeDriver` invokes them as part of the build-step
    // sequence defined by
    // `specs/Project-VM-Recipes.md §"Interaction with backends"`.
    // -----------------------------------------------------------------------

    /// Finalize a stopped VM as a named, content-addressed image.
    ///
    /// Tart: the stopped VM is itself the image (rename / clone). QEMU:
    /// `qemu-img convert -O qcow2`. Lima: `limactl save`. KubeVirt:
    /// `VirtualMachineExport` of the underlying DataVolume.
    ///
    /// Returns the name of the finalized image (typically `image_name`).
    fn finalize_as_image(&self, vm: &VmId, image_name: &str) -> Result<String, VmError> {
        let _ = (vm, image_name);
        Err(VmError::NotAvailable(self.id()))
    }

    /// Produce the `-running` variant by suspending a freshly-booted copy of
    /// `base_image` and finalizing the suspended state as `suspended_image`.
    ///
    /// Tart: `tart suspend`. QEMU: `virsh save`. Lima/KubeVirt: not yet
    /// implemented (returns `NotAvailable`).
    fn suspend_to_image(&self, base_image: &str, suspended_image: &str) -> Result<String, VmError> {
        let _ = (base_image, suspended_image);
        Err(VmError::NotAvailable(self.id()))
    }

    /// Return the backend-native content digest of a named image.
    ///
    /// Tart: `tart digest <image>`. QEMU/Lima: qcow2 file sha256.
    /// KubeVirt: the OCI manifest digest. Used by the recipe driver to
    /// fill cache-key field 1 (the base-image digest).
    fn image_digest(&self, image: &str) -> Result<String, VmError> {
        let _ = image;
        Err(VmError::NotAvailable(self.id()))
    }

    /// Check whether a provider-owned image reference currently resolves.
    ///
    /// The default first uses [`image_digest`](Self::image_digest). Backends
    /// without a digest implementation fall back to an exact match in
    /// [`list_images`](Self::list_images), whose contract is to return usable
    /// image references. File-backed backends should override this method so
    /// availability probes do not hash multi-gigabyte disk images.
    fn image_exists(&self, image: &str) -> Result<bool, VmError> {
        match self.image_digest(image) {
            Ok(_) => Ok(true),
            Err(VmError::NotFound(_)) => Ok(false),
            Err(VmError::NotAvailable(_)) => self
                .list_images()
                .map(|images| images.iter().any(|candidate| candidate == image)),
            Err(error) => Err(error),
        }
    }

    /// Return whether two usable provider-native references identify the same
    /// image-store entry.
    ///
    /// The default is deliberately exact. Backends that expose both aliases
    /// and canonical paths may override this method using the same resolver
    /// they use for launch and deletion. Callers must not approximate backend
    /// identity with basename or suffix comparisons: doing so can delete
    /// metadata for an unrelated registry repository or image-store path.
    fn image_references_equivalent(&self, left: &str, right: &str) -> Result<bool, VmError> {
        Ok(left == right)
    }

    /// SC22 C1a: repoint a rolling alias to an existing image.
    ///
    /// Tart: `tart clone <image> <tag>` (Tart aliases are just clones).
    /// Docker: `docker tag <image> <tag>`. Backends that don't expose a
    /// tagging primitive should keep the default
    /// [`VmError::NotAvailable`] so callers (`ah vm promote`) surface a
    /// clear "backend X doesn't support promote" message.
    fn tag_image(&self, image: &str, tag: &str) -> Result<(), VmError> {
        let _ = (image, tag);
        Err(VmError::NotAvailable(self.id()))
    }

    /// SC22 C1d: return the UTC creation timestamp of a named image.
    ///
    /// Used by `ah vm gc --older-than <DUR>` to decide whether an
    /// image should be deleted. Tart parses `tart list --format json`
    /// (the `size` and `state` columns include creation metadata);
    /// Docker uses `docker inspect`. The trait default is
    /// [`VmError::NotAvailable`] so backends that have no per-image
    /// creation timestamp (Lima/QEMU/Hyper-V via the current driver)
    /// keep working — `ah vm gc` falls back to the existing
    /// `--keep <N>` behavior and notes that `--older-than` was a
    /// no-op for those backends.
    fn image_created_at(&self, image: &str) -> Result<chrono::DateTime<chrono::Utc>, VmError> {
        let _ = image;
        Err(VmError::NotAvailable(self.id()))
    }

    /// Return provider-reported image size metadata.
    ///
    /// Backends that can cheaply expose only one accounting model should fill
    /// the corresponding optional field and leave the other as `None`.
    fn image_size(&self, image: &str) -> Result<VmImageSize, VmError> {
        let _ = image;
        Err(VmError::NotAvailable(self.id()))
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn orchestrator_test_log_path(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("target/test-logs/ah-vm-orchestrator");
        std::fs::create_dir_all(&dir).expect("create orchestrator test log directory");
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock before epoch")
            .as_nanos();
        dir.join(format!("{name}-{}-{nanos}.log", std::process::id()))
    }

    /// Verify that the `VmOrchestrator` trait compiles with the required bounds
    /// and that all supporting types can be constructed and used correctly.
    ///
    /// This test validates:
    /// - Trait object safety (`dyn VmOrchestrator`)
    /// - `Send + Sync` bound propagation on trait objects
    /// - Construction of all public data types
    /// - All `VmError` variants can be created
    /// - `VmState` equality comparisons work
    /// - `Default` impl on `ExecOptions` works
    /// - `Display` impl on `VmState` works
    /// - `Serialize`/`Deserialize` on data types work (via serde_json
    ///   round-trip)
    #[test]
    #[serial_test::parallel(env)]
    fn test_vm_orchestrator_trait_compiles() {
        // 1. Trait is object-safe: we can name `dyn VmOrchestrator`.
        fn _assert_object_safe(_: &dyn VmOrchestrator) {}

        // 2. Send + Sync bounds propagate to trait objects.
        fn _assert_send_sync<T: Send + Sync>() {}
        _assert_send_sync::<Box<dyn VmOrchestrator>>();

        // 3. VmState: construction, equality, Display, Copy.
        let state = VmState::Running;
        assert_eq!(state, VmState::Running);
        assert_ne!(state, VmState::Stopped);
        assert_eq!(format!("{state}"), "running");
        let _copied: VmState = state; // Copy

        // 4. SshEndpoint: construction.
        let ssh = SshEndpoint {
            host: "127.0.0.1".to_string(),
            port: 22,
            user: "root".to_string(),
            identity_file: Some(PathBuf::from("/tmp/id_ed25519")),
        };
        // Clone works.
        let _ssh2 = ssh.clone();

        // 5. VmInfo: construction with all fields.
        let info = VmInfo {
            id: "vm-1".to_string(),
            name: "test-vm".to_string(),
            state: VmState::Stopped,
            arch: Some("x86_64".to_string()),
            os: Some("linux".to_string()),
            ssh_endpoint: Some(ssh),
        };
        // Debug works.
        let _ = format!("{info:?}");

        // 6. VmMount: construction.
        let mount = VmMount {
            name: "workspace",
            host_path: Path::new("/host/workspace"),
            guest_path: "/workspace",
            mode: VmMountMode::ReadWrite,
        };
        let _mount2 = mount.clone();
        assert!(mount.mode.is_writable());

        // VmMountMode: ReadOnly variant.
        let ro_mount = VmMount {
            name: "copilot-config",
            host_path: Path::new("/host/.config/github-copilot"),
            guest_path: "/Users/admin/.config/github-copilot",
            mode: VmMountMode::ReadOnly,
        };
        assert!(!ro_mount.mode.is_writable());
        assert_eq!(ro_mount.mode, VmMountMode::ReadOnly);
        assert_ne!(ro_mount.mode, VmMountMode::ReadWrite);

        // VmMountMode: serde round-trip.
        let json =
            serde_json::to_string(&VmMountMode::ReadWrite).expect("VmMountMode should serialize");
        let deser: VmMountMode =
            serde_json::from_str(&json).expect("VmMountMode should deserialize");
        assert_eq!(deser, VmMountMode::ReadWrite);

        // 7. VmCreateOptions: construction (no Default because `image` is required).
        let _opts = VmCreateOptions {
            name: Some("my-vm"),
            image: "ubuntu:24.04",
            cpus: Some(4),
            memory_mb: Some(8192),
            disk_gb: Some(50),
            mounts: vec![mount],
            ssh_user: None,
            cloud_init: Some(Path::new("/tmp/cloud-init.yaml")),
        };

        // 8. ExecOptions: Default works because all fields are Option/HashMap.
        let exec_opts = ExecOptions::default();
        assert!(exec_opts.cwd.is_none());
        assert!(exec_opts.env.is_empty());
        assert!(exec_opts.user.is_none());

        // 9. ExecResult: construction.
        let result = ExecResult {
            exit_code: 0,
            stdout: b"hello\n".to_vec(),
            stderr: Vec::new(),
        };
        assert_eq!(result.exit_code, 0);
        assert_eq!(result.stdout, b"hello\n");

        // 10. VmError: all variants can be constructed.
        let errors: Vec<VmError> = vec![
            VmError::NotAvailable("test"),
            VmError::NotFound("vm-999".to_string()),
            VmError::AlreadyExists("vm-1".to_string()),
            VmError::OperationFailed("disk full".to_string()),
            VmError::SshFailed("connection refused".to_string()),
            VmError::Timeout,
            VmError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "file not found",
            )),
            VmError::Other("something unexpected".to_string()),
        ];
        // Each error has a non-empty Display string.
        for err in &errors {
            let msg = format!("{err}");
            assert!(!msg.is_empty(), "VmError variant should have a message");
        }

        // 11. VmError implements std::error::Error.
        fn _assert_std_error<T: std::error::Error>() {}
        _assert_std_error::<VmError>();

        // 12. Serde round-trip on serializable types.
        let json = serde_json::to_string(&info).expect("VmInfo should serialize");
        let deser: VmInfo = serde_json::from_str(&json).expect("VmInfo should deserialize");
        assert_eq!(deser.id, "vm-1");
        assert_eq!(deser.state, VmState::Stopped);

        let json = serde_json::to_string(&VmState::Paused).expect("VmState should serialize");
        let deser: VmState = serde_json::from_str(&json).expect("VmState should deserialize");
        assert_eq!(deser, VmState::Paused);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn unsupported_non_qemu_backend_rejects_carrierless_image_build_before_creation() {
        use crate::backends::docker::DockerOrchestrator;

        let log_path = orchestrator_test_log_path(
            "unsupported-non-qemu-backend-rejects-carrierless-image-build",
        );
        let orchestrator = DockerOrchestrator::with_runtime(
            "this-runtime-must-not-be-executed-for-an-unsupported-policy",
        );
        let error = orchestrator
            .create_vm_with_bootstrap_carrier_policy(
                &VmCreateOptions {
                    name: Some("unsupported-policy"),
                    image: "fixture-image",
                    cpus: None,
                    memory_mb: None,
                    disk_gb: None,
                    mounts: Vec::new(),
                    ssh_user: None,
                    cloud_init: None,
                },
                BootstrapCarrierPolicy::AllowMissingForLocalImageBuild,
            )
            .expect_err("an unsupported backend must reject the exception before creation");
        std::fs::write(
            &log_path,
            format!("backend={}\nerror={error}\n", orchestrator.id()),
        )
        .expect("write unsupported-backend test log");

        assert!(
            matches!(error, VmError::NotAvailable(_)),
            "unsupported backend must fail closed without invoking its runtime: {error}; log={}",
            log_path.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn durable_rename_reports_post_publication_sync_failure_truthfully() {
        let log_path = orchestrator_test_log_path(
            "durable-rename-reports-post-publication-sync-failure-truthfully",
        );
        let temp = tempfile::tempdir().expect("create durable rename test directory");
        let staged = temp.path().join("ah-base.qcow2.importing");
        let destination = temp.path().join("ah-base.qcow2");
        fs::write(&staged, b"complete new image").expect("write staged image");
        fs::write(&destination, b"old image").expect("write old alias");

        let error = durable_rename_with_parent_sync(&staged, &destination, || {
            Err(io::Error::other("synthetic parent directory sync failure"))
        })
        .expect_err("post-publication sync failure must be reported");
        let destination_bytes = fs::read(&destination).expect("read published destination");
        let staged_exists = staged.exists();
        let message = error.to_string();
        fs::write(
            &log_path,
            format!(
                "error={message}\ndestination_bytes={destination_bytes:?}\nstaged_exists={staged_exists}\n"
            ),
        )
        .expect("write durable rename test log");

        let detail = error
            .as_publication_durability_unknown()
            .expect("error must retain typed post-publication details");
        assert_eq!(detail.destination(), destination);
        assert!(
            detail
                .source_error()
                .to_string()
                .contains("synthetic parent directory sync failure"),
            "wrong durability source: {}; log={}",
            detail.source_error(),
            log_path.display()
        );
        assert!(
            message.contains("already atomically published")
                && message.contains("crash durability is indeterminate"),
            "error must describe the observable post-publication state: {message}; log={}",
            log_path.display()
        );
        assert_eq!(
            destination_bytes,
            b"complete new image",
            "the complete staged image must already be visible; log={}",
            log_path.display()
        );
        assert!(
            !staged_exists,
            "rename must consume the staging path before directory sync; log={}",
            log_path.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn default_image_exists_uses_provider_image_listing_without_a_digest() {
        use crate::mock::MockVmOrchestrator;

        let log_path = orchestrator_test_log_path(
            "default_image_exists_uses_provider_image_listing_without_a_digest",
        );
        let orchestrator = MockVmOrchestrator::new().with_image("present-image");
        let present = orchestrator.image_exists("present-image");
        let missing = orchestrator.image_exists("missing-image");
        std::fs::write(
            &log_path,
            format!("present={present:?}\nmissing={missing:?}\n"),
        )
        .expect("write orchestrator test log");

        assert!(present.unwrap(), "log={}", log_path.display());
        assert!(!missing.unwrap(), "log={}", log_path.display());
        assert_eq!(
            orchestrator.calls_for("list_images").len(),
            2,
            "digest-less existence checks must consult the provider listing; log={}",
            log_path.display()
        );
    }
}
