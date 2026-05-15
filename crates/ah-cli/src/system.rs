// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
#![allow(clippy::disallowed_methods)] // System command prints human-readable output by design

//! `ah system` — Platform-level system configuration commands.
//!
//! Groups operations that configure the host OS for Agent Harbor, such as
//! enabling the FSKit extension on macOS.

use anyhow::Result;
use clap::{Subcommand, ValueEnum};
use std::path::PathBuf;

const ENV_AGENTFS_BUMP_BACKING_DIR: &str = "AGENTFS_BUMP_BACKING_DIR";

/// Backstore selection for `create-fskit-image`. Mirrors
/// [`agentfs::hdiutil::FskitBackstore`] for clap's value-enum derivation.
#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum FskitBackstoreArg {
    /// Default kernel-offloaded path (used by the production FSKit mount).
    /// File content lives on the device, served by the bump allocator.
    Default,
    /// User-space `InMemoryBackend` path. Writes the FSKit InMemory marker
    /// at offset 0 so the FSKit extension's `loadResource` opts the mount
    /// out of `FSVolumeKernelOffloadedIOOperations`.
    InMemory,
}

#[derive(Subcommand, Clone)]
pub enum SystemCommands {
    /// Enable platform-specific system extensions (e.g. FSKit on macOS)
    EnableExtensions,
    /// Create (or re-tag) a sparse FSKit backing image, optionally writing the
    /// InMemory backstore marker so the FSKit extension serves the volume via
    /// user-space `ReadWriteOperations` rather than `blockmapFile`.
    ///
    /// Equivalent to `mkfile -n <SIZE> <PATH>` plus, when `--backstore
    /// in-memory`, writing the magic marker that
    /// [`agentfs::modes::FSKIT_INMEMORY_BACKSTORE_MARKER`] declares. Used by
    /// `scripts/create-test-filesystems.sh` to provision the persistent
    /// FSKit test mounts; safe for any caller that needs the same shape.
    CreateFskitImage {
        /// Output path for the sparse backing image. Created if it doesn't
        /// exist; if it exists and matches the requested size, only the
        /// marker (if any) is rewritten so this command is idempotent.
        #[arg(value_name = "PATH")]
        path: PathBuf,

        /// Capacity in megabytes. The file is sparse (`mkfile -n`) so
        /// actual disk usage is negligible until written through.
        #[arg(long, value_name = "MB")]
        capacity_mb: u32,

        /// Backstore selection. Defaults to the kernel-offloaded path.
        #[arg(long, value_enum, default_value_t = FskitBackstoreArg::Default)]
        backstore: FskitBackstoreArg,
    },
    /// Attach an FSKit backing image as a raw block device and mount it via
    /// `mount -F -t AgentHarborFS`. Idempotent: if the mount point is
    /// already mounted, nothing happens.
    ///
    /// On the first attempt after deploying a new extension `mount -F` may
    /// fail because `fskit_agent` has a stale extension cache; this command
    /// sends `SIGHUP` to `fskit_agent` and retries once before giving up.
    MountFskitImage {
        /// Path to the sparse backing image (must exist).
        #[arg(long, value_name = "PATH")]
        image: PathBuf,

        /// Mount point. Created if it doesn't exist.
        #[arg(long, value_name = "PATH")]
        mount_point: PathBuf,

        /// Optional file to write the resulting device path
        /// (e.g. `/dev/disk7`) so a later `unmount-fskit` can detach it.
        #[arg(long, value_name = "PATH")]
        device_file: Option<PathBuf>,
    },
    /// Unmount an FSKit volume and optionally detach the underlying block
    /// device. Idempotent: missing mount or device is treated as success.
    UnmountFskit {
        /// Mount point to unmount.
        #[arg(long, value_name = "PATH")]
        mount_point: PathBuf,

        /// Optional file containing the device path written by
        /// `mount-fskit-image`. When provided the file is consumed: the
        /// device is detached and the file removed.
        #[arg(long, value_name = "PATH")]
        device_file: Option<PathBuf>,

        /// If set, also delete the backing image after detach.
        #[arg(long, value_name = "PATH")]
        remove_image: Option<PathBuf>,
    },
    /// Configure the BumpAllocator backstore on an already-mounted FSKit
    /// volume by writing the `user.afs.backstore` xattr. The extension
    /// allocates an internal temp file of `--capacity-mb` megabytes
    /// (sandbox-safe; the extension can't open device paths by path).
    ConfigureFskitBackstore {
        /// Mount point of an FSKit volume.
        #[arg(value_name = "MOUNT_POINT")]
        mount_point: PathBuf,

        /// BumpAllocator capacity in megabytes.
        #[arg(long, value_name = "MB")]
        capacity_mb: u64,

        /// Block size in bytes (typically 4096).
        #[arg(long, default_value_t = 4096)]
        block_size: u64,
    },
}

impl SystemCommands {
    pub async fn run(self) -> Result<()> {
        match self {
            SystemCommands::EnableExtensions => enable_extensions().await,
            SystemCommands::CreateFskitImage {
                path,
                capacity_mb,
                backstore,
            } => create_fskit_image(path, capacity_mb, backstore).await,
            SystemCommands::MountFskitImage {
                image,
                mount_point,
                device_file,
            } => mount_fskit_image(image, mount_point, device_file).await,
            SystemCommands::UnmountFskit {
                mount_point,
                device_file,
                remove_image,
            } => unmount_fskit(mount_point, device_file, remove_image).await,
            SystemCommands::ConfigureFskitBackstore {
                mount_point,
                capacity_mb,
                block_size,
            } => configure_fskit_backstore(mount_point, capacity_mb, block_size).await,
        }
    }
}

async fn enable_extensions() -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        if !agentfs::modes::is_macos_15_4_or_later() {
            println!("FSKit extensions require macOS 15.4 or later. Skipping.");
            return Ok(());
        }

        match agentfs::modes::enable_fskit_extension() {
            Ok(true) => {
                println!("FSKit extension enabled successfully.");
                // Give fskit_agent a moment to process the SIGHUP
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                if agentfs::modes::is_fskit_extension_active() {
                    println!("Extension is now active.");
                } else {
                    println!(
                        "Extension enabled but not yet active. It may take a moment to register."
                    );
                }
            }
            Ok(false) => {
                println!("FSKit extension was already enabled.");
                if agentfs::modes::is_fskit_extension_active() {
                    println!("Extension is active.");
                } else {
                    println!(
                        "Extension is enabled but not active. Try restarting the app or running:"
                    );
                    println!("  kill -HUP $(pgrep fskit_agent)");
                }
            }
            Err(e) => {
                anyhow::bail!("Failed to enable FSKit extension: {e}");
            }
        }
        Ok(())
    }

    #[cfg(not(target_os = "macos"))]
    {
        println!("No platform extensions to enable on this OS.");
        Ok(())
    }
}

#[cfg(target_os = "macos")]
async fn create_fskit_image(
    path: PathBuf,
    capacity_mb: u32,
    backstore: FskitBackstoreArg,
) -> Result<()> {
    use agentfs::hdiutil::{
        FskitBackstore, create_backing_image_for_backstore, write_fskit_inmemory_marker,
    };

    let kind = match backstore {
        FskitBackstoreArg::Default => FskitBackstore::Default,
        FskitBackstoreArg::InMemory => FskitBackstore::InMemory,
    };

    if path.exists() {
        // Idempotent: if the image is already there, just (re)write the marker
        // when an InMemory image is requested. Resizing an existing sparse
        // file is not in scope for this command — callers that change the
        // requested capacity should remove the file first.
        if matches!(kind, FskitBackstore::InMemory) {
            write_fskit_inmemory_marker(&path).await.map_err(|e| anyhow::anyhow!("{e}"))?;
            println!(
                "FSKit image already exists at {}; refreshed InMemory marker.",
                path.display()
            );
        } else {
            println!(
                "FSKit image already exists at {}; nothing to do (default backstore).",
                path.display()
            );
        }
        return Ok(());
    }

    create_backing_image_for_backstore(&path, capacity_mb, kind)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;

    let size_label = if capacity_mb >= 1024 && capacity_mb.is_multiple_of(1024) {
        format!("{}GB", capacity_mb / 1024)
    } else {
        format!("{}MB", capacity_mb)
    };
    let backstore_label = match kind {
        FskitBackstore::Default => "default",
        FskitBackstore::InMemory => "in-memory (marker written)",
    };
    println!(
        "Created {size_label} sparse FSKit backing image at {} [{backstore_label}].",
        path.display()
    );
    Ok(())
}

#[cfg(not(target_os = "macos"))]
async fn create_fskit_image(
    _path: PathBuf,
    _capacity_mb: u32,
    _backstore: FskitBackstoreArg,
) -> Result<()> {
    anyhow::bail!("create-fskit-image is only available on macOS")
}

/// Filesystem type expected by `mount -F`. Mirrors `FSKIT_FS_TYPE` in
/// `crates/agentfs/src/modes/fskit.rs` and `FSShortName` in the extension
/// `Info.plist`.
#[cfg(target_os = "macos")]
const FSKIT_FS_TYPE: &str = "AgentHarborFS";

#[cfg(target_os = "macos")]
async fn mount_fskit_image(
    image: PathBuf,
    mount_point: PathBuf,
    device_file: Option<PathBuf>,
) -> Result<()> {
    use agentfs::hdiutil::{attach_raw_device, detach_device};

    if !image.exists() {
        anyhow::bail!("FSKit backing image not found: {}", image.display());
    }

    // Idempotency: if the mount point is already mounted, nothing to do.
    if is_mount_point_mounted(&mount_point).await? {
        println!("FSKit volume already mounted at {}", mount_point.display());
        return Ok(());
    }

    std::fs::create_dir_all(&mount_point).map_err(|e| {
        anyhow::anyhow!(
            "Failed to create mount point {}: {}",
            mount_point.display(),
            e
        )
    })?;

    let device = attach_raw_device(&image)
        .await
        .map_err(|e| anyhow::anyhow!("hdiutil attach failed: {e}"))?;
    println!("Attached {} as {}", image.display(), device);

    if let Some(path) = device_file.as_ref() {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::write(path, format!("{device}\n")).map_err(|e| {
            anyhow::anyhow!("Failed to write device file {}: {}", path.display(), e)
        })?;
    }

    if let Err(e) = run_mount_with_retry(&device, &mount_point).await {
        // Mount failed — clean up the attach so the next run starts clean.
        let _ = detach_device(&device).await;
        if let Some(path) = device_file.as_ref() {
            let _ = std::fs::remove_file(path);
        }
        return Err(e);
    }

    println!("Mounted {} via FSKit at {}", device, mount_point.display());
    Ok(())
}

#[cfg(not(target_os = "macos"))]
async fn mount_fskit_image(
    _image: PathBuf,
    _mount_point: PathBuf,
    _device_file: Option<PathBuf>,
) -> Result<()> {
    anyhow::bail!("mount-fskit-image is only available on macOS")
}

#[cfg(target_os = "macos")]
async fn unmount_fskit(
    mount_point: PathBuf,
    device_file: Option<PathBuf>,
    remove_image: Option<PathBuf>,
) -> Result<()> {
    use agentfs::hdiutil::detach_device;

    // 1. Unmount (force fallback) if mounted.
    if is_mount_point_mounted(&mount_point).await? {
        if !run_umount(&mount_point, false).await {
            println!("Normal unmount failed, trying force unmount...");
            if !run_umount(&mount_point, true).await {
                eprintln!("WARNING: Failed to unmount {}", mount_point.display());
            }
        } else {
            println!("Unmounted {}", mount_point.display());
        }
    } else {
        println!("Mount point {} was not mounted", mount_point.display());
    }

    // 2. Detach the block device, if known.
    if let Some(path) = device_file.as_ref() {
        if path.exists() {
            let device = std::fs::read_to_string(path)
                .map_err(|e| {
                    anyhow::anyhow!("Failed to read device file {}: {}", path.display(), e)
                })?
                .trim()
                .to_string();
            if !device.is_empty() {
                if let Err(e) = detach_device(&device).await {
                    eprintln!("WARNING: Failed to detach {device}: {e}");
                } else {
                    println!("Detached {device}");
                }
            }
            let _ = std::fs::remove_file(path);
        }
    }

    // 3. Optionally delete the backing image.
    if let Some(image) = remove_image.as_ref() {
        match std::fs::remove_file(image) {
            Ok(()) => println!("Removed backing image {}", image.display()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => eprintln!("WARNING: Failed to remove {}: {}", image.display(), e),
        }
    }

    // 4. Clean up the (now-empty) mount point directory.
    let _ = std::fs::remove_dir(&mount_point);

    Ok(())
}

#[cfg(not(target_os = "macos"))]
async fn unmount_fskit(
    _mount_point: PathBuf,
    _device_file: Option<PathBuf>,
    _remove_image: Option<PathBuf>,
) -> Result<()> {
    anyhow::bail!("unmount-fskit is only available on macOS")
}

#[cfg(target_os = "macos")]
async fn configure_fskit_backstore(
    mount_point: PathBuf,
    capacity_mb: u64,
    block_size: u64,
) -> Result<()> {
    use tokio::process::Command;

    let capacity_bytes = capacity_mb
        .checked_mul(1024 * 1024)
        .ok_or_else(|| anyhow::anyhow!("capacity-mb overflow"))?;
    let mut payload = serde_json::json!({
        "capacity": capacity_bytes,
        "block_size": block_size,
    });
    if let Ok(backing_dir) = std::env::var(ENV_AGENTFS_BUMP_BACKING_DIR) {
        if !backing_dir.is_empty() {
            payload["backing_dir"] = serde_json::Value::String(backing_dir);
        }
    }
    let json = payload.to_string();

    let output = Command::new("xattr")
        .arg("-w")
        .arg("user.afs.backstore")
        .arg(&json)
        .arg(mount_point.as_os_str())
        .output()
        .await
        .map_err(|e| anyhow::anyhow!("Failed to run xattr: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!(
            "xattr -w user.afs.backstore failed (exit {}): {}",
            output.status.code().unwrap_or(-1),
            stderr.trim()
        );
    }
    println!(
        "Configured BumpAllocator backstore on {} ({} bytes, block_size={})",
        mount_point.display(),
        capacity_bytes,
        block_size
    );
    Ok(())
}

#[cfg(not(target_os = "macos"))]
async fn configure_fskit_backstore(
    _mount_point: PathBuf,
    _capacity_mb: u64,
    _block_size: u64,
) -> Result<()> {
    anyhow::bail!("configure-fskit-backstore is only available on macOS")
}

#[cfg(target_os = "macos")]
async fn is_mount_point_mounted(mount_point: &std::path::Path) -> Result<bool> {
    use tokio::process::Command;

    let output = Command::new("mount")
        .output()
        .await
        .map_err(|e| anyhow::anyhow!("Failed to run mount: {e}"))?;
    if !output.status.success() {
        anyhow::bail!("mount(8) returned non-zero exit");
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let target = mount_point.to_string_lossy();
    let canonical = std::fs::canonicalize(mount_point)
        .ok()
        .map(|p| p.to_string_lossy().into_owned());
    Ok(stdout.lines().any(|line| {
        line.contains(target.as_ref())
            || canonical.as_ref().map(|c| line.contains(c.as_str())).unwrap_or(false)
    }))
}

/// Run `mount -F -t AgentHarborFS <device> <mount_point>`. On first failure
/// (e.g. stale `fskit_agent` extension cache after a fresh deploy), send
/// `SIGHUP` to `fskit_agent` and retry once before propagating the error.
#[cfg(target_os = "macos")]
async fn run_mount_with_retry(device: &str, mount_point: &std::path::Path) -> Result<()> {
    use tokio::process::Command;
    use tokio::time::{Duration, sleep};

    async fn attempt(device: &str, mount_point: &std::path::Path) -> bool {
        let output = Command::new("mount")
            .args(["-F", "-t", FSKIT_FS_TYPE, device])
            .arg(mount_point)
            .output()
            .await;
        // mount -F can succeed even with non-zero exit and stderr noise; the
        // real test is `mount(8)` showing the volume afterwards.
        let _ = output;
        // Give the kernel/fskitd a moment to update the mount table.
        sleep(Duration::from_millis(500)).await;
        is_mount_point_mounted(mount_point).await.unwrap_or(false)
    }

    if attempt(device, mount_point).await {
        return Ok(());
    }

    // First attempt failed — this often happens right after deploying a new
    // extension when fskit_agent still has a stale extension cache. SIGHUP
    // forces it to re-discover the extension; then we retry once.
    eprintln!("mount -F failed on first attempt; refreshing fskit_agent and retrying...");
    if let Ok(output) = Command::new("pgrep").arg("fskit_agent").output().await {
        if let Some(pid) = String::from_utf8_lossy(&output.stdout).split_whitespace().next() {
            let _ = Command::new("kill").args(["-HUP", pid]).output().await;
            sleep(Duration::from_secs(2)).await;
        }
    }

    if attempt(device, mount_point).await {
        return Ok(());
    }

    anyhow::bail!(
        "Failed to mount {} at {} via FSKit (after fskit_agent SIGHUP retry). \
         Check `log show --predicate 'subsystem == \"com.agentharbor.AgentHarborFS\"' --last 1m`.",
        device,
        mount_point.display()
    )
}

#[cfg(target_os = "macos")]
async fn run_umount(mount_point: &std::path::Path, force: bool) -> bool {
    use tokio::process::Command;

    let mut cmd = Command::new("umount");
    if force {
        cmd.arg("-f");
    }
    cmd.arg(mount_point);
    cmd.output().await.map(|o| o.status.success()).unwrap_or(false)
}
