// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared hdiutil provisioning utilities for macOS.
//!
//! These functions wrap macOS-specific tools (`mkfile`, `hdiutil`) for creating
//! sparse backing images, attaching/detaching block devices, and creating RAM
//! disks. They are used by both `FSKitMode::setup()` and the resource pool.

#[cfg(target_os = "macos")]
use std::path::Path;

/// Backstore selection for FSKit backing images created via this module.
///
/// Controls whether the FSKit backstore opt-out marker is written to the
/// backing image. See [`crate::modes::FSKIT_INMEMORY_BACKSTORE_MARKER`] for
/// the rationale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FskitBackstore {
    /// Default — kernel-offloaded I/O via `DeviceAllocator` or, post-xattr,
    /// `BumpAllocator`. Used by the production FSKit mount path.
    Default,
    /// User-space I/O via the FsCore's `InMemoryBackend`. Writes the
    /// `FSKIT_INMEMORY_BACKSTORE_MARKER` to byte 0 of the backing image so
    /// the FSKit extension's `loadResource` picks the non-offloaded volume
    /// class.
    InMemory,
}

/// Create a sparse backing image file using `mkfile -n`, optionally tagging it
/// with the FSKit InMemory backstore marker.
///
/// `mkfile -n` creates a sparse file that doesn't actually consume disk space
/// until written to. When `backstore` is [`FskitBackstore::InMemory`] the
/// magic marker [`crate::modes::FSKIT_INMEMORY_BACKSTORE_MARKER`] is written
/// at offset 0 so the FSKit extension routes I/O through user-space
/// `ReadWriteOperations` rather than `blockmapFile`.
///
/// # Arguments
///
/// * `path` - Path where the backing image file will be created.
/// * `size_mb` - Size of the image in megabytes.
/// * `backstore` - Whether to tag the image as an InMemory mount.
#[cfg(target_os = "macos")]
pub async fn create_backing_image_for_backstore(
    path: &Path,
    size_mb: u32,
    backstore: FskitBackstore,
) -> Result<(), String> {
    create_backing_image(path, size_mb).await?;
    if backstore == FskitBackstore::InMemory {
        write_fskit_inmemory_marker(path).await?;
    }
    Ok(())
}

/// Write the FSKit InMemory backstore marker to byte 0 of an existing backing
/// image. Idempotent — overwrites the first bytes regardless of prior content.
#[cfg(target_os = "macos")]
pub async fn write_fskit_inmemory_marker(path: &Path) -> Result<(), String> {
    use tokio::fs::OpenOptions;
    use tokio::io::AsyncWriteExt;

    let mut file = OpenOptions::new()
        .write(true)
        .open(path)
        .await
        .map_err(|e| format!("Failed to open backing image at {}: {}", path.display(), e))?;
    file.write_all(crate::modes::FSKIT_INMEMORY_BACKSTORE_MARKER)
        .await
        .map_err(|e| format!("Failed to write FSKit InMemory marker: {}", e))?;
    file.flush()
        .await
        .map_err(|e| format!("Failed to flush FSKit InMemory marker: {}", e))?;
    Ok(())
}

/// Create a sparse backing image file using `mkfile -n`.
///
/// The image is created at the given path. `mkfile -n` creates a sparse file
/// that doesn't actually consume disk space until written to.
///
/// # Arguments
///
/// * `path` - Path where the backing image file will be created.
/// * `size_mb` - Size of the image in megabytes.
#[cfg(target_os = "macos")]
pub async fn create_backing_image(path: &Path, size_mb: u32) -> Result<(), String> {
    use tokio::process::Command;
    use tracing::debug;

    let size_arg = format!("{}m", size_mb);
    let path_str = path
        .to_str()
        .ok_or_else(|| format!("Invalid UTF-8 in path: {}", path.display()))?;

    debug!(
        "Creating {}MB sparse backing image at {}",
        size_mb,
        path.display()
    );

    let output = Command::new("mkfile")
        .args(["-n", &size_arg, path_str])
        .output()
        .await
        .map_err(|e| format!("Failed to run mkfile: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "mkfile failed (exit {}): {}",
            output.status.code().unwrap_or(-1),
            stderr
        ));
    }

    Ok(())
}

/// Attach a raw disk image as a block device using `hdiutil attach`.
///
/// Runs `hdiutil attach -imagekey diskimage-class=CRawDiskImage -nomount <path>`
/// which attaches the image as a raw block device without mounting it.
///
/// # Returns
///
/// The device path (e.g. "/dev/disk8").
#[cfg(target_os = "macos")]
pub async fn attach_raw_device(image_path: &Path) -> Result<String, String> {
    use tokio::process::Command;
    use tracing::{debug, info};

    let path_str = image_path
        .to_str()
        .ok_or_else(|| format!("Invalid UTF-8 in path: {}", image_path.display()))?;

    debug!("Attaching raw disk image: {}", image_path.display());

    let output = Command::new("hdiutil")
        .args([
            "attach",
            "-imagekey",
            "diskimage-class=CRawDiskImage",
            "-nomount",
            path_str,
        ])
        .output()
        .await
        .map_err(|e| format!("Failed to run hdiutil attach: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "hdiutil attach failed (exit {}): {}",
            output.status.code().unwrap_or(-1),
            stderr
        ));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    debug!("hdiutil attach output: {}", stdout.trim());

    parse_device_path(&stdout)
        .ok_or_else(|| {
            format!(
                "Could not parse device path from hdiutil output: {}",
                stdout.trim()
            )
        })
        .inspect(|dev| info!("Attached device: {}", dev))
}

/// Detach a block device using `hdiutil detach`.
///
/// Tries a normal detach first. If that fails, falls back to a force detach.
#[cfg(target_os = "macos")]
pub async fn detach_device(device_path: &str) -> Result<(), String> {
    use tokio::process::Command;
    use tokio::time::{Duration, sleep};
    use tracing::{debug, warn};

    const FORCE_DETACH_ATTEMPTS: u32 = 10;
    const FORCE_DETACH_RETRY_DELAY: Duration = Duration::from_millis(250);

    debug!("Detaching device: {}", device_path);

    let result = Command::new("hdiutil").args(["detach", device_path]).output().await;

    match result {
        Ok(output) if output.status.success() => {
            debug!("Device {} detached successfully", device_path);
            Ok(())
        }
        Ok(output) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            warn!(
                "hdiutil detach failed for {}, trying force: {}",
                device_path,
                stderr.trim()
            );
            let mut last_error = String::new();
            for attempt in 1..=FORCE_DETACH_ATTEMPTS {
                let force_result =
                    Command::new("hdiutil").args(["detach", "-force", device_path]).output().await;
                match force_result {
                    Ok(fo) if fo.status.success() => {
                        debug!(
                            "Device {} force-detached successfully on attempt {}",
                            device_path, attempt
                        );
                        return Ok(());
                    }
                    Ok(fo) => {
                        let stderr = String::from_utf8_lossy(&fo.stderr);
                        last_error = format!(
                            "hdiutil detach -force failed for {} with status {:?}: {}",
                            device_path,
                            fo.status.code(),
                            stderr.trim()
                        );
                    }
                    Err(e) => {
                        last_error = format!(
                            "Failed to run hdiutil detach -force for {}: {}",
                            device_path, e
                        );
                    }
                }

                if attempt < FORCE_DETACH_ATTEMPTS {
                    sleep(FORCE_DETACH_RETRY_DELAY).await;
                }
            }

            Err(last_error)
        }
        Err(e) => Err(format!(
            "Failed to run hdiutil detach for {}: {}",
            device_path, e
        )),
    }
}

/// Create a RAM disk of the specified size.
///
/// Uses `hdiutil attach -nomount ram://<sectors>` where sectors = size_bytes / 512.
///
/// # Returns
///
/// The device path (e.g. "/dev/disk9").
#[cfg(target_os = "macos")]
pub async fn create_ram_disk(size_bytes: u64) -> Result<String, String> {
    use tokio::process::Command;
    use tracing::{debug, info};

    let sectors = size_bytes / 512;
    let ram_url = format!("ram://{}", sectors);

    debug!(
        "Creating RAM disk: {} bytes ({} sectors)",
        size_bytes, sectors
    );

    let output = Command::new("hdiutil")
        .args(["attach", "-nomount", &ram_url])
        .output()
        .await
        .map_err(|e| format!("Failed to run hdiutil attach for RAM disk: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "hdiutil attach ram:// failed (exit {}): {}",
            output.status.code().unwrap_or(-1),
            stderr
        ));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    debug!("hdiutil attach ram:// output: {}", stdout.trim());

    parse_device_path(&stdout)
        .ok_or_else(|| {
            format!(
                "Could not parse device path from hdiutil ram:// output: {}",
                stdout.trim()
            )
        })
        .inspect(|dev| info!("Created RAM disk device: {}", dev))
}

/// Parse a `/dev/diskN` device path from hdiutil output.
///
/// hdiutil outputs lines like:
/// ```text
/// /dev/disk8              Apple_partition_scheme
/// ```
/// We extract the first whitespace-delimited token that starts with `/dev/disk`.
#[cfg(any(target_os = "macos", test))]
fn parse_device_path(output: &str) -> Option<String> {
    for line in output.lines() {
        let token = line.split_whitespace().next().unwrap_or("");
        if token.starts_with("/dev/disk") {
            return Some(token.to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_device_path_typical() {
        let output = "/dev/disk8\t\tApple_partition_scheme\n";
        assert_eq!(parse_device_path(output), Some("/dev/disk8".to_string()));
    }

    #[test]
    fn test_parse_device_path_multiple_lines() {
        let output = "some preamble\n/dev/disk12   Apple_partition_scheme\n";
        assert_eq!(parse_device_path(output), Some("/dev/disk12".to_string()));
    }

    #[test]
    fn test_parse_device_path_no_match() {
        let output = "nothing useful here\n";
        assert_eq!(parse_device_path(output), None);
    }

    #[test]
    fn test_parse_device_path_empty() {
        assert_eq!(parse_device_path(""), None);
    }
}
