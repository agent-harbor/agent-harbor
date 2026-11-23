// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! FSKitMode - Apple FSKit filesystem backend for AgentHarborFS.
//!
//! This mode uses Apple's FSKit framework (macOS 15.4+) to mount a user-space
//! filesystem. Unlike FUSE, FSKit is a native Apple framework that doesn't
//! require kernel extensions.
//!
//! # How It Works
//!
//! 1. Check that the AgentHarborFS FSKit extension is installed and activated
//! 2. Create a backing disk image using hdiutil
//! 3. Attach the image as a raw device
//! 4. Mount using `mount -F -t AgentHarborFS <device> <mount_point>`
//! 5. Applications access files normally through the mount point
//!
//! # Requirements
//!
//! - macOS 15.4+ (Sequoia)
//! - AgentHarborFS FSKit extension installed (in the app bundle
//!   `/Applications/Agent Harbor.app/Contents/Extensions/`)
//! - Extension activated via System Settings
//! - Developer mode enabled for development: `sudo systemextensionsctl developer on`
//!
//! # Platform Support
//!
//! FSKit is macOS-only. On other platforms, use FUSE or Interpose modes.

use async_trait::async_trait;
use std::path::Path;

use crate::capability::Capability;
use crate::config::ModeConfig;
use crate::error::AgentHarborFsError;
use crate::mode::AgentHarborFsMode;
use crate::output::{CommandOutput, SetupResult};

/// Magic marker written at offset 0 of an FSKit backing image to opt the mount
/// out of kernel-offloaded I/O.
///
/// When this marker is present at byte 0 of the block device backing an FSKit
/// volume, the AgentHarborFS FSKit extension's `loadResource` instantiates the
/// user-space `AgentHarborFsVolume` (no `FSVolumeKernelOffloadedIOOperations`
/// conformance) and skips `af_init_device_allocator`, so the FsCore retains
/// its default `InMemoryBackend` and content lives in process memory rather
/// than being routed through `blockmapFile` / `DeviceAllocatorBackend`.
///
/// This byte sequence is a contract between this Rust constant and the
/// equivalent constant in the FSKit Swift extension at
/// `adapters/macos/xcode/AgentHarborFSKitExtension/AgentHarborFSKitExtension/AgentHarborFsUnary.swift`
/// (see `inMemoryBackstoreMarker`). The two MUST stay in sync — there is no
/// FFI to share it because the Swift extension reads the bytes from the
/// kernel block resource and never calls into Rust during the marker check.
///
/// Why a disk magic marker rather than a `mount -o` option: `mount -F` for
/// `FSUnaryFileSystem` only accepts `-f` (force) and `--rdonly` per Apple's
/// FSKit documentation, and the macOS `mount(8)` tool rejects extra
/// arguments to the FSKit invocation form. The on-disk marker is therefore
/// the smallest available opt-in mechanism.
pub const FSKIT_INMEMORY_BACKSTORE_MARKER: &[u8] = b"AGENTHARBORFS_MARKER_INMEMORY";

/// Parse a macOS version string and check if it meets the minimum requirement.
///
/// Version strings are in the format "major.minor" or "major.minor.patch".
/// Returns `true` if the parsed version >= (min_major, min_minor).
///
/// This is a pure string-parsing function with no platform dependency, placed
/// at module level so it can be tested on all platforms.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // Used in tests on all platforms
pub(crate) fn parse_macos_version_at_least(version: &str, min_major: u32, min_minor: u32) -> bool {
    let parts: Vec<&str> = version.split('.').collect();
    if parts.len() < 2 {
        return false;
    }
    let major: u32 = match parts[0].parse() {
        Ok(v) => v,
        Err(_) => return false,
    };
    let minor: u32 = match parts[1].parse() {
        Ok(v) => v,
        Err(_) => return false,
    };
    (major, minor) >= (min_major, min_minor)
}

/// Pure decision behind [`fskit_unavailable_reason`]: given the two probed
/// conditions — whether the host is macOS 15.4+ and whether the AgentHarborFS
/// FSKit extension (`extension_id`) is registered — return the downgrade
/// message, or `None` when FSKit is usable (both hold).
///
/// Split out from the live probes so the distinction between the two failing
/// conditions is unit-testable on any platform. Keeping the two cases separate
/// is the point: a silent fallback to interpose is indistinguishable from
/// "interpose is the intended default" unless the unmet condition is named
/// (issue 2026-11-17: the FSKit->interpose downgrade on macOS is silent).
///
/// Only the macOS `fskit_unavailable_reason` and the unit tests call this, so
/// on a non-macOS non-test build it has no caller; the lint allowance is gated
/// to exactly that case rather than applied unconditionally.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn fskit_downgrade_message(
    is_macos_15_4: bool,
    extension_active: bool,
    extension_id: &str,
) -> Option<String> {
    if is_macos_15_4 && extension_active {
        return None;
    }
    if !is_macos_15_4 {
        // The version gate: nothing on this host can enable FSKit.
        Some(
            "FSKit requires macOS 15.4+ (Sequoia); this host is older, so \
             AgentHarborFS falls back to the interpose backend"
                .to_string(),
        )
    } else {
        // macOS 15.4+, but the extension is not registered: this is remediable.
        Some(format!(
            "the AgentHarborFS FSKit extension ({extension_id}) is not \
             registered with the system (pluginkit does not list it), so FSKit \
             cannot mount and AgentHarborFS falls back to the interpose \
             backend; register the signed FSKit system extension to enable FSKit"
        ))
    }
}

// FSKit is only available on macOS 15.4+ (Sequoia)
#[cfg(target_os = "macos")]
pub(crate) mod fskit_impl {
    use super::*;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::Instant;
    use tempfile::TempDir;
    use tokio::process::Command;
    use tokio::time::{Duration, sleep};
    use tracing::{debug, info, warn};

    /// Default size of the sparse backing image in megabytes.
    ///
    /// FSKit requires a raw disk image as a backing store. 50 MB is sufficient
    /// for typical AgentHarborFS operations and matches the size used in the reference
    /// shell test (`tests/fskit/test_basic_mount.sh`).
    ///
    /// This default is used when `ModeConfig::sparse_device_size_mb` is not set.
    const DEFAULT_BACKING_IMAGE_SIZE_MB: u32 = 50;

    /// Block size used by the FSKit BumpAllocator backstore.
    const BUMP_ALLOCATOR_BLOCK_SIZE: u64 = 4096;

    /// Maximum number of retries when verifying the mount succeeded.
    ///
    /// FSKit can report `mount -F` completion before the extension-published
    /// volume appears in the mount table, especially when the full Rust suite is
    /// concurrently exercising daemon-backed filesystems. Keep this bounded, but
    /// give the system extension enough time to publish the successful mount.
    const MOUNT_VERIFY_RETRIES: u32 = 120;

    /// Delay between mount verification retries.
    const MOUNT_VERIFY_DELAY: Duration = Duration::from_millis(250);

    /// Number of command retry rounds used when unmounting.
    const UNMOUNT_COMMAND_RETRIES: u32 = 8;

    /// Number of mount-table polling attempts after an unmount command reports success.
    const UNMOUNT_VERIFY_RETRIES: u32 = 40;

    /// Delay between unmount retry and verification attempts.
    const UNMOUNT_RETRY_DELAY: Duration = Duration::from_millis(250);

    /// The FSKit extension bundle identifier for AgentHarborFS.
    const FSKIT_EXTENSION_ID: &str = "com.agentharbor.AgentHarbor.AgentHarborFS";

    /// The FSKit module plugin protocol used for extension discovery.
    const FSKIT_MODULE_PROTOCOL: &str = "com.apple.fskit.fsmodule";

    /// The filesystem type name used in `mount -F -t <type>`.
    const FSKIT_FS_TYPE: &str = "AgentHarborFS";

    /// Internal state for an active FSKit mount.
    ///
    /// Holds all resources needed for cleanup in reverse order:
    /// device detach, image removal (via TempDir drop), and unmount.
    struct FSKitState {
        /// Mount point path inside the temporary directory.
        mount_point: PathBuf,
        /// Device path obtained from `hdiutil attach` (e.g., `/dev/disk8`).
        device_path: String,
        /// Path to the sparse backing disk image file.
        #[allow(dead_code)]
        backing_image: PathBuf,
        /// Temporary directory that owns the backing image and mount point.
        /// Dropped automatically during cleanup, removing all contained files.
        _temp_dir: TempDir,
    }

    impl Drop for FSKitState {
        /// Best-effort safety net for the case where a mount is dropped without
        /// a successful `teardown()` - e.g. a panic between `setup()` and
        /// `teardown()`. Without this, the raw `hdiutil` attachment leaks into
        /// macOS `fskitd`, which leaks a file descriptor per attached image and
        /// eventually wedges every FSKit mount (it is SIP-protected and cannot
        /// be restarted, so recovery then requires a reboot).
        ///
        /// `teardown()` clears `device_path` after detaching, so this is a
        /// no-op on the normal path. This runs synchronously (`Drop` cannot
        /// await) and cannot help when the process is hard-killed (SIGKILL) -
        /// the shared `scripts/cleanup-leaked-fskit-attachments.sh` sweep covers
        /// that remaining case.
        fn drop(&mut self) {
            use ah_process_output::ReliableOutput;
            if self.device_path.is_empty() {
                return;
            }
            warn!(
                "FSKitState dropped without teardown; detaching leaked device {}",
                self.device_path
            );
            // Clean `umount` only — NOT `umount -f`. A forced unmount does not
            // tear down the FileProvider-backed FSKit volume; it leaves a zombie
            // that stays registered in livefsd (blocking future mounts at this
            // path with error 516) and keeps the device pinned. A clean umount
            // removes the registration; then the device detaches normally.
            let _ = std::process::Command::new("umount").arg(&self.mount_point).reliable_output();
            let _ = std::process::Command::new("hdiutil")
                .args(["detach", "-force"])
                .arg(&self.device_path)
                .reliable_output();
        }
    }

    struct MountCommandOutcome {
        status_code: Option<i32>,
        stdout: String,
        stderr: String,
    }

    impl MountCommandOutcome {
        fn describe(&self) -> String {
            format!(
                "mount -F exit={:?}, stdout={:?}, stderr={:?}",
                self.status_code, self.stdout, self.stderr
            )
        }
    }

    /// Check if the AgentHarborFS FSKit extension is activated.
    ///
    /// Uses `pluginkit -m -p com.apple.fskit.fsmodule` to query registered
    /// FSKit modules and looks for the AgentHarborFS extension identifier.
    ///
    /// # Returns
    ///
    /// `true` if the extension is found in the pluginkit output, `false` if
    /// the command fails or the extension is not listed.
    pub fn is_fskit_extension_active() -> bool {
        use ah_process_output::ReliableOutput;
        let output = std::process::Command::new("pluginkit")
            .args(["-m", "-p", FSKIT_MODULE_PROTOCOL])
            .reliable_output();
        match output {
            Ok(out) => {
                let stdout = String::from_utf8_lossy(&out.stdout);
                stdout.contains(FSKIT_EXTENSION_ID)
            }
            Err(_) => false,
        }
    }

    /// Check if the current macOS version is 15.4 or later (Sequoia).
    ///
    /// FSKit user-space filesystem support requires macOS 15.4+. This function
    /// parses the macOS product version from `sw_vers -productVersion` output.
    ///
    /// # Returns
    ///
    /// `true` if macOS version >= 15.4, `false` if the version is older or
    /// cannot be determined.
    pub fn is_macos_15_4_or_later() -> bool {
        use ah_process_output::ReliableOutput;
        let output = std::process::Command::new("sw_vers")
            .args(["-productVersion"])
            .reliable_output();
        match output {
            Ok(out) => {
                let version = String::from_utf8_lossy(&out.stdout).trim().to_string();
                super::parse_macos_version_at_least(&version, 15, 4)
            }
            Err(_) => false,
        }
    }

    /// Check if FSKit transport is fully supported on the current system.
    ///
    /// This combines both version detection and extension activation:
    /// - macOS version must be 15.4+ (Sequoia with FSKit support)
    /// - AgentHarborFS FSKit extension must be installed and activated
    ///
    /// Use this function for auto-selection logic. Use `is_fskit_extension_active()`
    /// when you only need the extension check (e.g., for test skip logic).
    pub fn supports_fskit() -> bool {
        is_macos_15_4_or_later() && is_fskit_extension_active()
    }

    /// When FSKit cannot be auto-selected on this macOS host, a message naming
    /// the specific unmet condition and its remedy; `None` when FSKit is usable
    /// (`supports_fskit()` is true).
    ///
    /// This distinguishes the two ways `supports_fskit()` is false so the
    /// FSKit->interpose downgrade is actionable rather than silent (used by the
    /// `AgentHarborFsProvider` mode resolution and the `ah health` fs-snapshot
    /// check):
    ///
    /// - macOS older than 15.4 — the FSKit user-space-filesystem floor
    ///   ([`is_macos_15_4_or_later`]); nothing on this host can enable FSKit.
    /// - macOS 15.4+ but the AgentHarborFS FSKit extension is not registered
    ///   with the system ([`is_fskit_extension_active`] — `pluginkit` does not
    ///   list it); the remedy is to register the signed system extension.
    pub fn fskit_unavailable_reason() -> Option<String> {
        super::fskit_downgrade_message(
            is_macos_15_4_or_later(),
            is_fskit_extension_active(),
            FSKIT_EXTENSION_ID,
        )
    }

    /// Enable the AgentHarborFS FSKit extension by writing to the
    /// `enabledModules.plist` and signaling `fskit_agent` to reload.
    ///
    /// macOS 15.4's System Settings FSKit UI is broken for third-party
    /// extensions (team ID filtering bug in fskitd). This function
    /// enables the extension directly by modifying the user-writable
    /// plist that fskit_agent reads on SIGHUP.
    ///
    /// # Returns
    ///
    /// - `Ok(true)` if the extension was newly enabled
    /// - `Ok(false)` if it was already enabled (no changes made)
    /// - `Err` on I/O or plist manipulation failure
    pub fn enable_fskit_extension() -> Result<bool, std::io::Error> {
        use ah_process_output::ReliableOutput;
        use std::io;

        let home = dirs::home_dir().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "cannot determine home directory")
        })?;
        let plist_path = home
            .join("Library/Group Containers/group.com.apple.fskit.settings/enabledModules.plist");
        let bundle_id = FSKIT_EXTENSION_ID;

        // Ensure the Group Container directory exists
        if let Some(parent) = plist_path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        // Check if already enabled
        if plist_path.exists() {
            let output = std::process::Command::new("plutil")
                .args(["-convert", "json", "-o", "-"])
                .arg(&plist_path)
                .reliable_output()?;
            if output.status.success() {
                if let Ok(modules) = serde_json::from_slice::<Vec<String>>(&output.stdout) {
                    if modules.contains(&bundle_id.to_string()) {
                        return Ok(false);
                    }
                }
            }
        }

        // Create the plist if it doesn't exist
        if !plist_path.exists() {
            let status = std::process::Command::new("plutil")
                .args(["-create", "array"])
                .arg(&plist_path)
                .status()?;
            if !status.success() {
                return Err(io::Error::other("plutil -create array failed"));
            }
        }

        // Insert the bundle ID at index 0
        let status = std::process::Command::new("plutil")
            .args(["-insert", "0", "-string", bundle_id])
            .arg(&plist_path)
            .status()?;
        if !status.success() {
            return Err(io::Error::other("plutil -insert failed"));
        }

        // Signal fskit_agent to reload its configuration
        let pgrep = std::process::Command::new("pgrep").arg("fskit_agent").reliable_output()?;
        if pgrep.status.success() {
            let pid_str = String::from_utf8_lossy(&pgrep.stdout).trim().to_string();
            if let Ok(pid) = pid_str.parse::<i32>() {
                // SAFETY: Sending SIGHUP to an existing process is safe.
                unsafe {
                    libc::kill(pid, libc::SIGHUP);
                }
            }
        }

        Ok(true)
    }

    /// Create a sparse backing disk image using the shared hdiutil utility.
    ///
    /// The image is created inside the given temporary directory with the
    /// specified size in megabytes.
    async fn create_backing_image(
        temp_dir: &std::path::Path,
        size_mb: u32,
        backstore: crate::hdiutil::FskitBackstore,
    ) -> Result<PathBuf, AgentHarborFsError> {
        let image_path = temp_dir.join("backing.dmg");
        // Tag the image so the extension picks the right I/O path. Without the
        // InMemory marker the extension takes the kernel-offloaded
        // `blockmapFile` route, whose `DeviceAllocatorBackend::allocate`
        // RESERVES an extent and deliberately does not write the data. Overlay
        // copy-up then sets the stream size from the lower file's length while
        // the reserved blocks are never written — so a lower-only file reads
        // back at the correct SIZE and all ZERO BYTES. `ls -l` right, `cat`
        // returns NULs: silently wrong data rather than an error.
        crate::hdiutil::create_backing_image_for_backstore(&image_path, size_mb, backstore)
            .await
            .map_err(AgentHarborFsError::MountFailed)?;
        Ok(image_path)
    }

    /// Attach a raw disk image using the shared hdiutil utility.
    /// Returns the device path (e.g., `/dev/disk8`).
    async fn attach_device(image_path: &std::path::Path) -> Result<String, AgentHarborFsError> {
        crate::hdiutil::attach_raw_device(image_path)
            .await
            .map_err(AgentHarborFsError::MountFailed)
    }

    /// Detach a device using the shared hdiutil utility.
    async fn detach_device(device_path: &str) -> Result<(), AgentHarborFsError> {
        crate::hdiutil::detach_device(device_path).await.map_err(|e| {
            warn!("Failed to detach device {}: {}", device_path, e);
            AgentHarborFsError::MountFailed(format!(
                "Failed to detach FSKit backing device {device_path}: {e}"
            ))
        })
    }

    async fn run_mount_command(
        device_path: &str,
        mount_point: &std::path::Path,
    ) -> Result<MountCommandOutcome, AgentHarborFsError> {
        let output = Command::new("mount")
            .args([
                "-F",
                "-t",
                FSKIT_FS_TYPE,
                device_path,
                mount_point.to_str().unwrap(),
            ])
            .output()
            .await
            .map_err(|e| {
                AgentHarborFsError::MountFailed(format!("Failed to run mount -F: {}", e))
            })?;

        // Log but don't fail on non-zero exit - mount -F often reports errors
        // even when the mount succeeds. We verify with `mount | grep` below.
        let outcome = MountCommandOutcome {
            status_code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).trim().to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        };

        if !output.status.success() {
            debug!(
                "mount -F exited with status {} (this may be normal): {}",
                output.status.code().unwrap_or(-1),
                outcome.stderr
            );
        }

        Ok(outcome)
    }

    async fn refresh_fskit_agent_after_mount_failure() {
        warn!("Refreshing fskit_agent after FSKit mount failure");

        let output = match Command::new("pgrep").arg("fskit_agent").output().await {
            Ok(output) => output,
            Err(err) => {
                warn!(error = %err, "failed to locate fskit_agent for refresh");
                return;
            }
        };

        let Some(pid) = String::from_utf8_lossy(&output.stdout)
            .split_whitespace()
            .next()
            .map(str::to_owned)
        else {
            warn!("fskit_agent was not running during FSKit mount refresh");
            return;
        };

        if let Err(err) = Command::new("kill").args(["-HUP", &pid]).output().await {
            warn!(pid = %pid, error = %err, "failed to signal fskit_agent for refresh");
            return;
        }

        tokio::time::sleep(Duration::from_secs(2)).await;
    }

    /// Mount the FSKit filesystem using `mount -F`.
    ///
    /// Runs `mount -F -t AgentHarborFS <device> <mount_point>`. This command
    /// may print "Unable to invoke task" to stderr and exit non-zero even when
    /// the mount actually succeeds (a known macOS quirk). Therefore, the mount
    /// is always verified separately using `mount | grep`.
    async fn mount_fskit(
        device_path: &str,
        mount_point: &std::path::Path,
    ) -> Result<MountCommandOutcome, AgentHarborFsError> {
        info!(
            "Mounting FSKit filesystem: device={}, mount_point={}",
            device_path,
            mount_point.display()
        );

        let first_outcome = run_mount_command(device_path, mount_point).await?;
        tokio::time::sleep(MOUNT_VERIFY_DELAY).await;
        let mount_candidates = mount_visibility_candidates(mount_point);
        if mount_table_contains_any(&mount_candidates).await? {
            return Ok(first_outcome);
        }

        refresh_fskit_agent_after_mount_failure().await;
        run_mount_command(device_path, mount_point).await
    }

    fn push_unique_candidate(candidates: &mut Vec<String>, candidate: String) {
        if !candidates.iter().any(|existing| existing == &candidate) {
            candidates.push(candidate);
        }
    }

    /// Return mount table path spellings that can identify this mount point.
    ///
    /// macOS commonly canonicalizes `/var` to `/private/var` in `mount` output.
    /// Tests and callers often create temporary mount points via `std::env::temp_dir()`,
    /// which returns `/var/folders/...`, so checking only the original spelling
    /// can miss a successfully mounted filesystem.
    pub(super) fn mount_visibility_candidates(mount_point: &std::path::Path) -> Vec<String> {
        let mut candidates = Vec::new();
        let raw = mount_point.to_string_lossy().into_owned();
        push_unique_candidate(&mut candidates, raw.clone());

        if let Ok(canonical) = std::fs::canonicalize(mount_point) {
            push_unique_candidate(&mut candidates, canonical.to_string_lossy().into_owned());
        }

        if let Some(path_under_var) = raw.strip_prefix("/var/") {
            push_unique_candidate(&mut candidates, format!("/private/var/{path_under_var}"));
        }

        candidates
    }

    pub(super) async fn mount_table_contains_any(
        mount_candidates: &[String],
    ) -> Result<bool, AgentHarborFsError> {
        let output = Command::new("mount")
            .output()
            .await
            .map_err(|e| AgentHarborFsError::MountFailed(format!("Failed to run mount: {}", e)))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(AgentHarborFsError::MountFailed(format!(
                "mount command exited with status {:?}: {}",
                output.status.code(),
                stderr.trim()
            )));
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        Ok(mount_candidates.iter().any(|candidate| stdout.contains(candidate)))
    }

    /// Verify that a filesystem is mounted at the given mount point.
    ///
    /// Polls `mount` output for the mount point path, retrying up to
    /// `MOUNT_VERIFY_RETRIES` times with `MOUNT_VERIFY_DELAY` between
    /// attempts. This is necessary because `mount -F` may return before
    /// the mount is actually visible.
    async fn verify_mount(mount_point: &std::path::Path) -> Result<(), AgentHarborFsError> {
        let mount_candidates = mount_visibility_candidates(mount_point);
        for attempt in 1..=MOUNT_VERIFY_RETRIES {
            if mount_table_contains_any(&mount_candidates).await? {
                info!(
                    candidates = ?mount_candidates,
                    "Mount verified (attempt {}/{})",
                    attempt,
                    MOUNT_VERIFY_RETRIES
                );
                return Ok(());
            }

            debug!(
                candidates = ?mount_candidates,
                "Mount not yet visible (attempt {}/{})",
                attempt,
                MOUNT_VERIFY_RETRIES
            );
            sleep(MOUNT_VERIFY_DELAY).await;
        }

        Err(AgentHarborFsError::MountFailed(format!(
            "Mount at any of {:?} not visible after {} retries ({:?} total wait)",
            mount_candidates,
            MOUNT_VERIFY_RETRIES,
            MOUNT_VERIFY_DELAY * MOUNT_VERIFY_RETRIES,
        )))
    }

    /// Run a CLEAN `umount` (never `-f`). Forcing does not tear down a
    /// FileProvider-backed FSKit volume; it leaves a zombie registration.
    async fn run_umount(target: &str) -> Result<std::process::Output, std::io::Error> {
        Command::new("umount").arg(target).output().await
    }

    async fn wait_until_unmounted(mount_candidates: &[String]) -> Result<bool, AgentHarborFsError> {
        for attempt in 1..=UNMOUNT_VERIFY_RETRIES {
            if !mount_table_contains_any(mount_candidates).await? {
                info!(
                    candidates = ?mount_candidates,
                    "FSKit unmount verified (attempt {}/{})",
                    attempt,
                    UNMOUNT_VERIFY_RETRIES
                );
                return Ok(true);
            }

            sleep(UNMOUNT_RETRY_DELAY).await;
        }

        Ok(false)
    }

    /// Unmount a filesystem, falling back to force unmount on failure.
    async fn unmount(mount_point: &std::path::Path) -> Result<(), AgentHarborFsError> {
        let mount_candidates = mount_visibility_candidates(mount_point);
        debug!(candidates = ?mount_candidates, "Unmounting FSKit mount");

        if !mount_table_contains_any(&mount_candidates).await? {
            debug!(candidates = ?mount_candidates, "FSKit mount already absent");
            return Ok(());
        }

        let mut errors = Vec::new();

        // Only ever CLEAN `umount`. A forced unmount (`umount -f` /
        // `diskutil unmount force`) does NOT tear down a FileProvider-backed
        // FSKit volume — it leaves a "zombie": the volume stays registered in
        // livefsd (so the next mount at this path fails with LiveFS error 516)
        // and the backing device stays pinned by fskitd. If a clean umount
        // cannot succeed, the mount is genuinely wedged; we return an error so
        // the caller can escalate to a full fskitd reset (see the daemon's
        // reset operation) rather than silently zombifying the mount point.
        for attempt in 1..=UNMOUNT_COMMAND_RETRIES {
            for candidate in &mount_candidates {
                match run_umount(candidate).await {
                    Ok(output) if output.status.success() => {
                        debug!(
                            target = %candidate,
                            attempt,
                            "umount command succeeded; verifying mount table"
                        );
                        if wait_until_unmounted(&mount_candidates).await? {
                            return Ok(());
                        }
                        errors.push(format!(
                            "umount {candidate} reported success but mount remained visible"
                        ));
                    }
                    Ok(output) => {
                        let stderr = String::from_utf8_lossy(&output.stderr);
                        let message = format!(
                            "umount {candidate} failed with status {:?}: {}",
                            output.status.code(),
                            stderr.trim()
                        );
                        debug!("{message}");
                        errors.push(message);
                    }
                    Err(e) => {
                        let message = format!("failed to run umount {candidate}: {e}");
                        warn!("{message}");
                        errors.push(message);
                    }
                }
            }

            if !mount_table_contains_any(&mount_candidates).await? {
                return Ok(());
            }

            sleep(UNMOUNT_RETRY_DELAY).await;
        }

        Err(AgentHarborFsError::MountFailed(format!(
            "Failed to cleanly unmount FSKit mount at any of {:?} (refusing to \
             force-unmount, which would leave a zombie livefsd registration; a \
             full fskitd reset is required): {}",
            mount_candidates,
            errors.join("; ")
        )))
    }

    /// Escalate a wedged FSKit teardown to the privileged daemon's reboot-free
    /// `fskitd` reset (Task-Resource-Management M0). Best-effort: returns a
    /// human-readable note describing the escalation outcome, which the caller
    /// folds into the teardown error for diagnosis.
    ///
    /// NOTE on the live-mount interaction: the daemon reset refuses while a live
    /// `AgentHarborFS` mount is still present (it is designed for the
    /// *post-unmount* leaked-registration / descriptor-exhaustion case,
    /// FsKit-Resource-Management.md §3.4 step 1). When a clean umount is
    /// genuinely exhausted the volume may still be listed, in which case the
    /// reset reports a refusal here rather than tearing down a live mount — that
    /// refusal is surfaced (not swallowed) so an operator can act.
    async fn escalate_teardown_to_daemon_reset() -> String {
        use ah_fs_snapshots_daemon::client::DaemonClient;

        // The client is blocking I/O; run it off the async runtime.
        let result = tokio::task::spawn_blocking(|| DaemonClient::new().reset_fskitd(false)).await;
        match result {
            Ok(Ok(message)) => {
                info!("escalated wedged FSKit teardown to daemon fskitd reset: {message}");
                format!("escalated to daemon fskitd reset: {message}")
            }
            Ok(Err(err)) => {
                warn!("daemon fskitd reset escalation failed: {err}");
                format!("daemon fskitd reset escalation failed: {err}")
            }
            Err(join_err) => {
                warn!("daemon fskitd reset escalation task panicked: {join_err}");
                format!("daemon fskitd reset escalation task error: {join_err}")
            }
        }
    }

    /// Wait for the filesystem to become ready after mounting.
    ///
    /// After `mount -F` succeeds and the mount is verified, there may be a
    /// brief delay before the filesystem is fully ready for I/O. This function
    /// polls by attempting to list the mount point directory.
    async fn wait_for_filesystem_ready(
        mount_point: &std::path::Path,
        timeout_duration: Duration,
    ) -> Result<(), AgentHarborFsError> {
        let start = Instant::now();
        let poll_interval = Duration::from_millis(100);

        while start.elapsed() < timeout_duration {
            // Try to read the directory to check if the filesystem is ready
            match tokio::fs::read_dir(mount_point).await {
                Ok(_) => {
                    debug!(
                        "Filesystem ready at {} after {:?}",
                        mount_point.display(),
                        start.elapsed()
                    );
                    return Ok(());
                }
                Err(_) => {
                    sleep(poll_interval).await;
                }
            }
        }

        Err(AgentHarborFsError::SetupTimeout(timeout_duration))
    }

    /// Configure the BumpAllocator backstore on an active FSKit mount.
    ///
    /// Writes the `user.afs.backstore` extended attribute on the mount root,
    /// which the Swift FSKit extension intercepts and uses to call
    /// `af_set_backstore_create()` or `af_set_backstore_create_in_dir()` FFI,
    /// creating a temp-file-backed bump allocator. Uses "capacity" mode because
    /// the FSKit extension sandbox prevents opening raw device paths directly.
    pub(super) fn bump_backstore_capacity_bytes(
        image_size_mb: u32,
    ) -> Result<u64, AgentHarborFsError> {
        u64::from(image_size_mb).checked_mul(1024 * 1024).ok_or_else(|| {
            AgentHarborFsError::InvalidConfig(format!(
                "FSKit BumpAllocator image size overflows u64: {image_size_mb} MiB"
            ))
        })
    }

    pub(super) fn backstore_xattr_payload(
        capacity_bytes: u64,
        block_size: u64,
        backing_dir: Option<&std::path::Path>,
    ) -> serde_json::Value {
        let mut payload = serde_json::json!({
            "capacity": capacity_bytes,
            "block_size": block_size,
        });
        if let Some(backing_dir) = backing_dir {
            payload["backing_dir"] =
                serde_json::Value::String(backing_dir.to_string_lossy().into_owned());
        } else if let Ok(backing_dir) = std::env::var(agentharborfs_core::vfs::ENV_BUMP_BACKING_DIR)
        {
            if !backing_dir.is_empty() {
                payload["backing_dir"] = serde_json::Value::String(backing_dir);
            }
        }
        payload
    }

    /// Point the mounted volume's overlay lower layer at `lower_root`.
    ///
    /// Writes the `user.afs.overlay` xattr on the mount root; the Swift extension
    /// handles that name by calling `af_set_overlay_root()`, which enables overlay
    /// mode and installs the lower filesystem (see `AgentHarborFsVolume.setXattr`).
    ///
    /// Without this, `ModeConfig::base_dir` was silently ignored for FSKit — the
    /// mount came up with overlay DISABLED, so there was no way to stand up an
    /// FSKit volume with a populated lower layer and therefore no way to run the
    /// overlay test corpus against this adapter. `WinFsp` already honoured
    /// `base_dir` (see `modes/winfsp.rs`); FSKit was the odd one out, which is why
    /// overlay-specific FSKit defects (identity for lower-only paths) shipped
    /// unnoticed.
    async fn configure_overlay_xattr(
        mount_point: &std::path::Path,
        lower_root: &std::path::Path,
    ) -> Result<(), AgentHarborFsError> {
        let lower = lower_root.to_string_lossy().to_string();
        debug!(
            "Setting overlay xattr on {}: lower_root={}",
            mount_point.display(),
            lower
        );

        let output = Command::new("xattr")
            .arg("-w")
            .arg("user.afs.overlay")
            .arg(&lower)
            .arg(mount_point.as_os_str())
            .output()
            .await
            .map_err(|e| {
                AgentHarborFsError::MountFailed(format!(
                    "Failed to run xattr to configure overlay: {}",
                    e
                ))
            })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(AgentHarborFsError::MountFailed(format!(
                "Failed to set overlay xattr (lower_root={}): {}",
                lower,
                stderr.trim()
            )));
        }
        Ok(())
    }

    async fn configure_backstore_xattr(
        mount_point: &std::path::Path,
        capacity_bytes: u64,
        backing_dir: &std::path::Path,
    ) -> Result<(), AgentHarborFsError> {
        // Use capacity mode: Rust creates a file-backed bump allocator inside
        // the extension. Match the backing image capacity so fresh per-test
        // mounts do not create larger sparse files than the test requested.
        let payload =
            backstore_xattr_payload(capacity_bytes, BUMP_ALLOCATOR_BLOCK_SIZE, Some(backing_dir));
        let json = payload.to_string();
        debug!(
            "Setting backstore xattr on {}: {}",
            mount_point.display(),
            json
        );

        let output = Command::new("xattr")
            .arg("-w")
            .arg("user.afs.backstore")
            .arg(&json)
            .arg(mount_point.as_os_str())
            .output()
            .await
            .map_err(|e| {
                AgentHarborFsError::MountFailed(format!(
                    "Failed to run xattr to configure backstore: {}",
                    e
                ))
            })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(AgentHarborFsError::MountFailed(format!(
                "Failed to set backstore xattr: {}",
                stderr
            )));
        }

        Ok(())
    }

    /// FSKit-based AgentHarborFS mode for macOS 15.4+.
    ///
    /// Manages the full mount lifecycle:
    /// 1. Extension validation (via pluginkit)
    /// 2. Backing disk image creation (via mkfile)
    /// 3. Device attachment (via hdiutil)
    /// 4. FSKit mount (via `mount -F`)
    /// 5. Cleanup in reverse order (unmount, detach, temp dir drop)
    pub struct FSKitMode {
        /// Internal state, set after `setup()` is called and cleared on `teardown()`.
        state: Arc<Mutex<Option<FSKitState>>>,
    }

    impl FSKitMode {
        /// Creates a new FSKitMode instance.
        pub fn new() -> Self {
            Self {
                state: Arc::new(Mutex::new(None)),
            }
        }

        /// Returns the device path and backing image path if the mount is active.
        ///
        /// This is used by the resource pool to save device info when returning
        /// an owned mount to the pool instead of tearing it down.
        pub fn device_info(&self) -> Option<(String, PathBuf)> {
            let guard = self.state.lock().unwrap();
            guard.as_ref().map(|s| (s.device_path.clone(), s.backing_image.clone()))
        }

        /// Disarm the [`FSKitState`] `Drop` safety net after the backing
        /// device's ownership has been transferred elsewhere - e.g. saved to
        /// the resource pool for reuse via [`device_info`](Self::device_info).
        ///
        /// Without this, dropping the mode after saving the device to the pool
        /// would `hdiutil detach` the very device the pool intends to reuse,
        /// silently invalidating the pooled entry.
        pub fn release_device_ownership(&self) {
            if let Some(state) = self.state.lock().unwrap().as_mut() {
                state.device_path.clear();
            }
        }
    }

    impl Default for FSKitMode {
        fn default() -> Self {
            Self::new()
        }
    }

    #[async_trait]
    impl AgentHarborFsMode for FSKitMode {
        fn name(&self) -> &'static str {
            "fskit"
        }

        async fn setup(&self, config: &ModeConfig) -> Result<SetupResult, AgentHarborFsError> {
            // Step 1: Verify the FSKit extension is registered and active.
            if !is_fskit_extension_active() {
                return Err(AgentHarborFsError::MountFailed(
                    "AgentHarborFS FSKit extension is not active. \
                     Ensure the AgentHarbor app is installed and the extension is \
                     enabled in System Settings > General > Login Items & Extensions > \
                     File System Extensions. For development, also run: \
                     sudo systemextensionsctl developer on"
                        .to_string(),
                ));
            }
            info!("FSKit extension verified as active");

            // Step 2: Create a temporary directory for the backing image and mount point.
            let temp_dir = tempfile::Builder::new()
                .prefix("agentharborfs-fskit-")
                .tempdir()
                .map_err(AgentHarborFsError::Io)?;

            debug!("Created temp directory: {}", temp_dir.path().display());

            // Step 3: Create the sparse backing disk image.
            let image_size_mb = if config.sparse_device_size_mb > 0 {
                config.sparse_device_size_mb
            } else {
                DEFAULT_BACKING_IMAGE_SIZE_MB
            };
            // `use_bump_allocator` selects the kernel-offloaded backstore; anything
            // else must run user-space I/O through the FsCore, which is what the
            // InMemory marker selects.
            let fskit_backstore = if config.use_bump_allocator {
                crate::hdiutil::FskitBackstore::Default
            } else {
                crate::hdiutil::FskitBackstore::InMemory
            };
            let backing_image =
                create_backing_image(temp_dir.path(), image_size_mb, fskit_backstore).await?;

            // Step 4: Attach the image as a raw block device.
            let device_path = attach_device(&backing_image).await?;

            // Step 5: Create the mount point directory inside the temp dir.
            let mount_point = temp_dir.path().join("mount");
            std::fs::create_dir_all(&mount_point).map_err(|e| {
                AgentHarborFsError::MountFailed(format!(
                    "Failed to create mount point {}: {}",
                    mount_point.display(),
                    e
                ))
            })?;

            // Step 6: Mount the FSKit filesystem.
            // If mount fails, we need to detach the device before returning.
            let mount_outcome = match mount_fskit(&device_path, &mount_point).await {
                Ok(outcome) => outcome,
                Err(e) => {
                    let _ = detach_device(&device_path).await;
                    return Err(e);
                }
            };

            if let Err(e) = verify_mount(&mount_point).await {
                let _ = detach_device(&device_path).await;
                return Err(AgentHarborFsError::MountFailed(format!(
                    "{e}; {}",
                    mount_outcome.describe()
                )));
            }

            // Step 7: Wait for the filesystem to be ready for I/O.
            if let Err(e) = wait_for_filesystem_ready(&mount_point, config.timeout).await {
                // Clean up on failure: unmount then detach
                let _ = unmount(&mount_point).await;
                let _ = detach_device(&device_path).await;
                return Err(e);
            }

            info!(
                "FSKit mount ready: mount_point={}, device={}",
                mount_point.display(),
                device_path
            );

            // Step 8: Configure BumpAllocator backstore if requested.
            // This sets the `user.afs.backstore` xattr on the mount root, which
            // the Swift extension handles by calling af_set_backstore() FFI to
            // switch the FsCore from InMemory to BumpAllocator mode.
            if config.use_bump_allocator {
                let capacity_bytes = bump_backstore_capacity_bytes(image_size_mb)?;
                let bump_backing_dir = temp_dir.path().join("bump-backstore");
                if let Err(e) =
                    configure_backstore_xattr(&mount_point, capacity_bytes, &bump_backing_dir).await
                {
                    warn!("Failed to configure BumpAllocator backstore: {}", e);
                    let _ = unmount(&mount_point).await;
                    let _ = detach_device(&device_path).await;
                    return Err(e);
                }
                info!("BumpAllocator backstore configured on {}", device_path);
            }

            // Step 9: Configure the overlay lower layer if the caller supplied one.
            // `base_dir` is what makes an overlay mount testable: it becomes the
            // read-only lower layer (see `ModeConfig::base_dir`).
            if let Some(base_dir) = config.base_dir.as_ref() {
                if let Err(e) = configure_overlay_xattr(&mount_point, base_dir).await {
                    warn!("Failed to configure overlay lower root: {}", e);
                    let _ = unmount(&mount_point).await;
                    let _ = detach_device(&device_path).await;
                    return Err(e);
                }
                info!(
                    "Overlay lower root configured on {}: {}",
                    mount_point.display(),
                    base_dir.display()
                );
            }

            // Step 10: Store state for teardown.
            let result_path = mount_point.clone();
            *self.state.lock().unwrap() = Some(FSKitState {
                mount_point,
                device_path,
                backing_image,
                _temp_dir: temp_dir,
            });

            // Step 11: Return the mount point as the working directory.
            Ok(SetupResult::new(result_path))
        }

        async fn execute_command(
            &self,
            command: &str,
            args: &[&str],
            working_dir: &Path,
        ) -> Result<CommandOutput, AgentHarborFsError> {
            // Verify setup was called
            {
                let state_guard = self.state.lock().unwrap();
                if state_guard.is_none() {
                    return Err(AgentHarborFsError::InvalidConfig(
                        "FSKitMode::execute_command() called before setup()".to_string(),
                    ));
                }
            }

            let start = Instant::now();

            debug!("Executing command: {} {:?}", command, args);

            let mut cmd = Command::new(command);
            cmd.args(args)
                .current_dir(working_dir)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());

            let output = cmd.output().await.map_err(|e| {
                AgentHarborFsError::CommandFailed(format!("Failed to execute {}: {}", command, e))
            })?;

            let duration = start.elapsed();

            debug!(
                "Command '{}' completed in {:?} with exit code {:?}",
                command,
                duration,
                output.status.code()
            );

            Ok(CommandOutput {
                exit_code: output.status.code().unwrap_or(-1),
                stdout: output.stdout,
                stderr: output.stderr,
                duration,
                working_dir: working_dir.to_path_buf(),
            })
        }

        async fn teardown(&self) -> Result<(), AgentHarborFsError> {
            // Take the state out of the mutex (idempotent: returns None on second call)
            let state_opt = {
                let mut guard = self.state.lock().unwrap();
                guard.take()
            };

            if let Some(mut state) = state_opt {
                info!(
                    "Tearing down FSKit mount: mount_point={}, device={}",
                    state.mount_point.display(),
                    state.device_path
                );

                // Step 1: Unmount the filesystem cleanly. `unmount` refuses to
                // force-unmount (which would leave a zombie livefsd
                // registration), so an Err here means the clean umount is
                // genuinely exhausted. Escalate to the privileged daemon's
                // reboot-free fskitd reset rather than surfacing a raw error.
                if let Err(err) = unmount(&state.mount_point).await {
                    let reset_note = escalate_teardown_to_daemon_reset().await;
                    let mut guard = self.state.lock().unwrap();
                    if guard.is_none() {
                        *guard = Some(state);
                    }
                    return Err(AgentHarborFsError::MountFailed(format!(
                        "{err}; {reset_note}"
                    )));
                }

                // Step 2: Detach the backing device
                if let Err(err) = detach_device(&state.device_path).await {
                    let mut guard = self.state.lock().unwrap();
                    if guard.is_none() {
                        *guard = Some(state);
                    }
                    return Err(err);
                }

                // Detach succeeded: disarm the `Drop` safety net so the state
                // drop below does not issue a redundant `hdiutil detach`.
                state.device_path.clear();

                // Step 3: _temp_dir is dropped here, cleaning up the backing
                // image and mount point directory automatically.
                debug!("FSKit teardown complete");
            }

            Ok(())
        }

        fn supports(&self, capability: Capability) -> bool {
            match capability {
                // FSKit uses an XPC-based control plane rather than traditional
                // ioctl. While FSKit supports rich control operations through its
                // native protocol, the ioctl capability is reported as unsupported
                // since the mechanism is fundamentally different.
                Capability::Ioctl => false,
            }
        }
    }
}

// On non-macOS, provide a stub that always fails
#[cfg(not(target_os = "macos"))]
mod fskit_impl {
    use super::*;

    /// Stub FSKitMode for non-macOS platforms.
    ///
    /// FSKit is only available on macOS 15.4+. This stub always returns
    /// errors when used, but allows the code to compile on all platforms.
    pub struct FSKitMode;

    impl FSKitMode {
        /// Creates a new FSKitMode instance (stub on unsupported platforms).
        pub fn new() -> Self {
            Self
        }

        /// Stub: always returns `None` on non-macOS platforms.
        pub fn device_info(&self) -> Option<(String, std::path::PathBuf)> {
            None
        }

        /// Stub: no-op on non-macOS platforms (no backing device exists).
        pub fn release_device_ownership(&self) {}
    }

    impl Default for FSKitMode {
        fn default() -> Self {
            Self::new()
        }
    }

    #[async_trait]
    impl AgentHarborFsMode for FSKitMode {
        fn name(&self) -> &'static str {
            "fskit"
        }

        async fn setup(&self, _config: &ModeConfig) -> Result<SetupResult, AgentHarborFsError> {
            Err(AgentHarborFsError::InvalidConfig(
                "FSKit mode is only available on macOS 15.4+".to_string(),
            ))
        }

        async fn execute_command(
            &self,
            _command: &str,
            _args: &[&str],
            _working_dir: &Path,
        ) -> Result<CommandOutput, AgentHarborFsError> {
            Err(AgentHarborFsError::CommandFailed(
                "FSKit mode is only available on macOS 15.4+".to_string(),
            ))
        }

        async fn teardown(&self) -> Result<(), AgentHarborFsError> {
            Ok(())
        }

        fn supports(&self, _capability: Capability) -> bool {
            false
        }
    }
}

pub use fskit_impl::FSKitMode;

/// Check if the AgentHarborFS FSKit extension is activated on this platform.
///
/// On macOS, delegates to the actual pluginkit-based check. On other
/// platforms, always returns `false` since FSKit is macOS-only.
#[cfg(target_os = "macos")]
pub use fskit_impl::is_fskit_extension_active;

#[cfg(not(target_os = "macos"))]
pub fn is_fskit_extension_active() -> bool {
    false
}

/// Check if the current macOS version is 15.4 or later (Sequoia).
///
/// On macOS, delegates to the actual `sw_vers`-based check. On other
/// platforms, always returns `false` since FSKit is macOS-only.
#[cfg(target_os = "macos")]
pub use fskit_impl::is_macos_15_4_or_later;

#[cfg(not(target_os = "macos"))]
pub fn is_macos_15_4_or_later() -> bool {
    false
}

/// Check if FSKit transport is fully supported on the current system.
///
/// On macOS, combines version check (15.4+) and extension activation check.
/// On other platforms, always returns `false`.
#[cfg(target_os = "macos")]
pub use fskit_impl::supports_fskit;

#[cfg(not(target_os = "macos"))]
pub fn supports_fskit() -> bool {
    false
}

/// When FSKit cannot be auto-selected, a message naming the unmet condition
/// and its remedy; `None` when FSKit is usable.
///
/// On macOS, distinguishes "older than 15.4" from "extension not registered"
/// so the FSKit->interpose downgrade is actionable. On other platforms FSKit
/// is never auto-selected, so there is no downgrade to report (`None`).
#[cfg(target_os = "macos")]
pub use fskit_impl::fskit_unavailable_reason;

#[cfg(not(target_os = "macos"))]
pub fn fskit_unavailable_reason() -> Option<String> {
    None
}

/// Enable the AgentHarborFS FSKit extension via plist modification.
///
/// On macOS, writes to the `enabledModules.plist` and signals `fskit_agent`.
/// On other platforms, returns an error since FSKit is macOS-only.
#[cfg(target_os = "macos")]
pub use fskit_impl::enable_fskit_extension;

#[cfg(not(target_os = "macos"))]
pub fn enable_fskit_extension() -> Result<bool, std::io::Error> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "FSKit is only available on macOS",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies that FSKitMode returns the correct mode name "fskit".
    #[test]
    fn test_fskit_mode_name() {
        let mode = FSKitMode::new();
        assert_eq!(mode.name(), "fskit");
    }

    const TEST_EXT_ID: &str = "com.agentharbor.AgentHarbor.AgentHarborFS";

    /// The downgrade decision names the version gate and the
    /// extension-not-registered gate distinctly, and is silent only when FSKit
    /// is fully usable. Regression guard for the silent-downgrade issue
    /// (2026-11-17): the two failing conditions must be distinguishable.
    #[test]
    fn fskit_downgrade_message_distinguishes_the_two_conditions() {
        // Both conditions met: no downgrade, no message.
        assert_eq!(
            super::fskit_downgrade_message(true, true, TEST_EXT_ID),
            None
        );

        // Version too old (whether or not the extension is "active"): the
        // message blames the version floor and offers no local remedy.
        for ext in [false, true] {
            let reason = super::fskit_downgrade_message(false, ext, TEST_EXT_ID)
                .expect("pre-15.4 must report a downgrade");
            assert!(
                reason.contains("15.4"),
                "pre-15.4 downgrade must name the version floor: {reason}"
            );
            assert!(
                !reason.contains("register"),
                "pre-15.4 downgrade must not suggest registering an extension: {reason}"
            );
        }

        // 15.4+ but the extension is not registered: the message blames the
        // extension and points at the remedy.
        let reason = super::fskit_downgrade_message(true, false, TEST_EXT_ID)
            .expect("an unregistered extension on 15.4+ must report a downgrade");
        assert!(
            reason.contains(TEST_EXT_ID),
            "extension downgrade must name the extension id: {reason}"
        );
        assert!(
            reason.contains("register"),
            "extension downgrade must point at the registration remedy: {reason}"
        );
        assert!(
            !reason.contains("15.4"),
            "extension downgrade must not blame the version floor: {reason}"
        );
    }

    /// `fskit_unavailable_reason()` is `None` exactly when FSKit is usable, and
    /// on a non-macOS target it is always `None` (FSKit is never auto-selected
    /// there, so there is no downgrade to report).
    #[test]
    fn fskit_unavailable_reason_agrees_with_supports_fskit() {
        assert_eq!(fskit_unavailable_reason().is_none(), supports_fskit());
        #[cfg(not(target_os = "macos"))]
        assert!(fskit_unavailable_reason().is_none());
    }

    /// Verifies that FSKitMode reports no ioctl support.
    ///
    /// FSKit uses a different control plane mechanism (XPC) rather than
    /// traditional ioctl, so this capability is reported as unsupported.
    #[test]
    fn test_fskit_mode_no_ioctl_support() {
        let mode = FSKitMode::new();
        assert!(
            !mode.supports(Capability::Ioctl),
            "FSKitMode should not report ioctl support"
        );
    }

    /// Verifies that teardown succeeds even without prior setup (idempotent).
    #[tokio::test]
    async fn test_fskit_mode_teardown_without_setup() {
        let mode = FSKitMode::new();
        let result = mode.teardown().await;
        assert!(
            result.is_ok(),
            "Teardown without prior setup should succeed"
        );
    }

    /// Verifies that setup fails with a meaningful error when the FSKit extension
    /// is not active, or succeeds if it happens to be available. On non-macOS
    /// platforms the stub always returns an error.
    #[tokio::test]
    async fn test_fskit_mode_setup_returns_error() {
        let mode = FSKitMode::new();
        let config = ModeConfig::default();
        let result = mode.setup(&config).await;

        // On non-macOS, the stub always fails. On macOS, it depends on
        // whether the FSKit extension is actually installed.
        #[cfg(not(target_os = "macos"))]
        assert!(
            result.is_err(),
            "Setup should return an error on non-macOS platforms"
        );

        #[cfg(target_os = "macos")]
        {
            if !fskit_impl::is_fskit_extension_active() {
                assert!(
                    result.is_err(),
                    "Setup should fail when FSKit extension is not active"
                );
                // Verify the error message is helpful
                let err_msg = format!("{}", result.unwrap_err());
                assert!(
                    err_msg.contains("extension"),
                    "Error should mention the extension: {}",
                    err_msg
                );
            } else {
                // Extension is active - setup may succeed or fail for other reasons.
                // If it succeeded, clean up.
                if let Ok(setup) = result {
                    let mount_candidates =
                        fskit_impl::mount_visibility_candidates(&setup.working_dir);
                    mode.teardown().await.expect("FSKit teardown should succeed");
                    let still_mounted = fskit_impl::mount_table_contains_any(&mount_candidates)
                        .await
                        .expect("mount table should be readable after FSKit teardown");
                    assert!(
                        !still_mounted,
                        "FSKit teardown left a visible mount at one of {mount_candidates:?}"
                    );
                }
            }
        }
    }

    /// Verifies that execute_command returns an error when called before setup.
    #[tokio::test]
    async fn test_fskit_mode_execute_returns_error() {
        let mode = FSKitMode::new();
        let result = mode.execute_command("ls", &["-la"], Path::new("/tmp")).await;
        assert!(
            result.is_err(),
            "execute_command should return an error when called before setup"
        );
    }

    /// Verifies version parsing logic with various version strings.
    #[test]
    fn test_version_parsing() {
        // Exact match
        assert!(parse_macos_version_at_least("15.4", 15, 4));
        // Higher minor
        assert!(parse_macos_version_at_least("15.5", 15, 4));
        // Higher major
        assert!(parse_macos_version_at_least("16.0", 15, 4));
        // With patch version
        assert!(parse_macos_version_at_least("15.4.1", 15, 4));
        // Lower minor
        assert!(!parse_macos_version_at_least("15.3", 15, 4));
        // Lower major
        assert!(!parse_macos_version_at_least("14.7", 15, 4));
        // Invalid version strings
        assert!(!parse_macos_version_at_least("", 15, 4));
        assert!(!parse_macos_version_at_least("abc", 15, 4));
        assert!(!parse_macos_version_at_least("15", 15, 4));
    }

    /// Verifies the macOS version detection function runs without panicking.
    #[test]
    fn test_parse_macos_version_at_least() {
        // On macOS, is_macos_15_4_or_later() should return a boolean without panicking
        #[cfg(target_os = "macos")]
        {
            let _ = fskit_impl::is_macos_15_4_or_later();
        }

        // On non-macOS, should always return false
        #[cfg(not(target_os = "macos"))]
        {
            assert!(!is_macos_15_4_or_later());
        }
    }

    /// Verifies that supports_fskit() combines version check and extension check.
    #[test]
    fn test_supports_fskit_returns_bool() {
        // Should return a boolean without panicking on any platform
        let _ = supports_fskit();

        // On non-macOS, should always be false
        #[cfg(not(target_os = "macos"))]
        assert!(!supports_fskit());
    }

    /// Verifies mount visibility checks accept macOS's canonical `/private/var`
    /// spelling for temporary paths created below `/var/folders`.
    #[cfg(target_os = "macos")]
    #[test]
    fn test_mount_visibility_candidates_include_private_var_alias() {
        let mount_point = Path::new("/var/folders/test/agentharborfs-fskit-test/mount");
        let candidates = fskit_impl::mount_visibility_candidates(mount_point);

        assert!(
            candidates
                .iter()
                .any(|candidate| candidate == "/var/folders/test/agentharborfs-fskit-test/mount"),
            "expected original mount path in candidates, got {candidates:?}"
        );
        assert!(
            candidates
                .iter()
                .any(|candidate| candidate
                    == "/private/var/folders/test/agentharborfs-fskit-test/mount"),
            "expected canonical /private/var alias in candidates, got {candidates:?}"
        );
    }

    /// Verifies fresh FSKit BumpAllocator mounts size their backing file from
    /// the configured sparse image instead of always creating a large default.
    #[cfg(target_os = "macos")]
    #[test]
    fn test_bump_backstore_capacity_matches_configured_image_size() {
        let capacity =
            fskit_impl::bump_backstore_capacity_bytes(4096).expect("capacity should fit in u64");
        assert_eq!(capacity, 4096 * 1024 * 1024);

        let backing_dir = Path::new("/tmp/agentharborfs-fskit-test-bump-backstore");
        let payload = fskit_impl::backstore_xattr_payload(capacity, 4096, Some(backing_dir));
        assert_eq!(payload["capacity"].as_u64(), Some(capacity));
        assert_eq!(payload["block_size"].as_u64(), Some(4096));
        assert_eq!(
            payload["backing_dir"].as_str(),
            Some("/tmp/agentharborfs-fskit-test-bump-backstore")
        );
    }

    // =========================================================================
    // Integration tests (actual FSKit filesystem operations)
    //
    // These tests require:
    // - macOS 15.4+ (Sequoia)
    // - AgentHarborFS FSKit extension installed and activated
    // - Developer mode enabled: sudo systemextensionsctl developer on
    //
    // Run with: cargo test -p agentharborfs -- --ignored
    // =========================================================================

    #[cfg(target_os = "macos")]
    mod integration {
        use super::*;
        use crate::config::ModeConfig;
        use std::time::Duration;
        use tracing::warn;

        /// Check if the FSKit extension is available on this system.
        fn fskit_available() -> bool {
            fskit_impl::is_fskit_extension_active()
        }

        /// Test that FSKitMode can set up and tear down the full mount lifecycle.
        ///
        /// This test verifies:
        /// - Extension check passes
        /// - Backing image creation and device attachment
        /// - FSKit mount via `mount -F`
        /// - Mount verification
        /// - Graceful teardown (unmount, detach, cleanup)
        #[tokio::test]
        #[ignore = "requires FSKit extension activated"]
        async fn test_fskit_mode_setup_teardown() {
            if !fskit_available() {
                warn!("Skipping test: FSKit extension not active");
                return;
            }

            let mode = FSKitMode::new();
            let config = ModeConfig {
                timeout: Duration::from_secs(30),
                ..Default::default()
            };

            let result = mode.setup(&config).await;
            match result {
                Ok(setup_result) => {
                    assert!(
                        setup_result.working_dir.exists(),
                        "Mount point should exist: {}",
                        setup_result.working_dir.display()
                    );

                    // Teardown should succeed
                    let teardown_result = mode.teardown().await;
                    assert!(
                        teardown_result.is_ok(),
                        "Teardown failed: {:?}",
                        teardown_result.err()
                    );
                }
                Err(e) => {
                    warn!("Setup failed: {:?}", e);
                    warn!("This may indicate:");
                    warn!("  - FSKit extension is not properly installed");
                    warn!("  - Developer mode is not enabled");
                    warn!("  - macOS version < 15.4");
                    panic!("FSKitMode setup failed: {:?}", e);
                }
            }
        }

        /// Test that FSKitMode can execute a simple command against the mount.
        ///
        /// This test verifies:
        /// - Commands run with the mount point as working directory
        /// - stdout/stderr are captured correctly
        /// - Exit codes are reported correctly
        #[tokio::test]
        #[ignore = "requires FSKit extension activated"]
        async fn test_fskit_mode_execute_command() {
            if !fskit_available() {
                warn!("Skipping test: FSKit extension not active");
                return;
            }

            let mode = FSKitMode::new();
            let config = ModeConfig {
                timeout: Duration::from_secs(30),
                ..Default::default()
            };

            let setup_result = mode
                .setup(&config)
                .await
                .expect("Setup should succeed for execute_command test");

            // Execute 'ls' command - should succeed on the mount point
            let output = mode
                .execute_command("ls", &["-la"], &setup_result.working_dir)
                .await
                .expect("ls command should succeed");

            assert_eq!(output.exit_code, 0, "ls should exit with code 0");

            // Execute 'echo' command to verify stdout capture
            let echo_output = mode
                .execute_command("echo", &["hello", "fskit"], &setup_result.working_dir)
                .await
                .expect("echo command should succeed");

            assert_eq!(echo_output.exit_code, 0);
            let stdout_str = String::from_utf8_lossy(&echo_output.stdout);
            assert!(
                stdout_str.contains("hello fskit"),
                "echo output should contain 'hello fskit', got: {}",
                stdout_str
            );

            // Teardown
            mode.teardown()
                .await
                .expect("Teardown should succeed after execute_command test");
        }

        /// Test that FSKitMode can create and read files on the mounted filesystem.
        ///
        /// This test verifies actual filesystem I/O operations work through
        /// the FSKit mount, including write and read-back.
        #[tokio::test]
        #[ignore = "requires FSKit extension activated"]
        async fn test_fskit_mode_file_operations() {
            if !fskit_available() {
                warn!("Skipping test: FSKit extension not active");
                return;
            }

            let mode = FSKitMode::new();
            let config = ModeConfig {
                timeout: Duration::from_secs(30),
                ..Default::default()
            };

            let setup_result = mode
                .setup(&config)
                .await
                .expect("Setup should succeed for file_operations test");

            let test_file = setup_result.working_dir.join("test_file.txt");
            let test_content = "Hello from FSKitMode integration test!";

            // Create a file using shell commands (via execute_command)
            let write_output = mode
                .execute_command(
                    "sh",
                    &[
                        "-c",
                        &format!("echo '{}' > '{}'", test_content, test_file.display()),
                    ],
                    &setup_result.working_dir,
                )
                .await
                .expect("write command should succeed");

            assert_eq!(
                write_output.exit_code,
                0,
                "write should exit with code 0, stderr: {}",
                String::from_utf8_lossy(&write_output.stderr)
            );

            // Read the file back
            let read_output = mode
                .execute_command(
                    "cat",
                    &[test_file.to_str().unwrap()],
                    &setup_result.working_dir,
                )
                .await
                .expect("cat command should succeed");

            assert_eq!(read_output.exit_code, 0, "cat should exit with code 0");
            let read_content = String::from_utf8_lossy(&read_output.stdout);
            assert!(
                read_content.contains(test_content),
                "File content should contain '{}', got: {}",
                test_content,
                read_content
            );

            // Teardown
            mode.teardown()
                .await
                .expect("Teardown should succeed after file_operations test");
        }
    }
}
