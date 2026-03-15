// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Drive substitution via `DefineDosDevice` for Windows sandbox namespace isolation.
//!
//! Creates a virtual drive letter mapping (e.g., `S:` → `Z:\branches\default`)
//! that provides a clean namespace for sandboxed processes, replacing the need
//! for `chroot` on Unix.

#![deny(clippy::unwrap_used, clippy::expect_used)]

/// Errors from drive substitution operations.
#[derive(Debug, thiserror::Error)]
pub enum DriveSubstError {
    #[error("failed to create drive substitution: {0}")]
    CreateFailed(String),
    #[error("failed to remove drive substitution: {0}")]
    RemoveFailed(String),
    #[error("no available drive letter")]
    NoAvailableDrive,
}

/// Create a drive substitution mapping.
///
/// Maps `drive` (e.g., `"S:"`) to `target` (e.g., `"Z:\\branches\\default"`).
/// This is equivalent to `subst S: Z:\branches\default` from the command line.
#[cfg(windows)]
pub fn create_drive_substitution(drive: &str, target: &str) -> Result<(), DriveSubstError> {
    use windows_sys::Win32::Storage::FileSystem::DefineDosDeviceW;

    let drive_wide: Vec<u16> = drive.encode_utf16().chain(std::iter::once(0)).collect();
    let target_wide: Vec<u16> = target.encode_utf16().chain(std::iter::once(0)).collect();

    let result = unsafe { DefineDosDeviceW(0, drive_wide.as_ptr(), target_wide.as_ptr()) };

    if result == 0 {
        return Err(DriveSubstError::CreateFailed(format!(
            "DefineDosDeviceW({drive} → {target}) failed: {}",
            std::io::Error::last_os_error()
        )));
    }

    tracing::info!("Created drive substitution: {drive} → {target}");
    Ok(())
}

/// Remove a drive substitution mapping.
#[cfg(windows)]
pub fn remove_drive_substitution(drive: &str) -> Result<(), DriveSubstError> {
    use windows_sys::Win32::Storage::FileSystem::{
        DDD_REMOVE_DEFINITION, DefineDosDeviceW,
    };

    let drive_wide: Vec<u16> = drive.encode_utf16().chain(std::iter::once(0)).collect();

    let result =
        unsafe { DefineDosDeviceW(DDD_REMOVE_DEFINITION, drive_wide.as_ptr(), std::ptr::null()) };

    if result == 0 {
        return Err(DriveSubstError::RemoveFailed(format!(
            "DefineDosDeviceW(remove {drive}) failed: {}",
            std::io::Error::last_os_error()
        )));
    }

    tracing::info!("Removed drive substitution: {drive}");
    Ok(())
}

/// Find an available drive letter for sandbox use.
///
/// Tries drive letters from S: down through G:, skipping any that are
/// already in use. The WinFSP drive (typically Z:) should be avoided
/// by the caller.
#[cfg(windows)]
pub fn find_available_subst_drive(exclude: &[char]) -> Result<String, DriveSubstError> {
    for letter in (b'G'..=b'S').rev() {
        let ch = letter as char;
        if exclude.contains(&ch) {
            continue;
        }

        let drive_path = format!("{}:\\", ch);
        if !std::path::Path::new(&drive_path).exists() {
            return Ok(format!("{}:", ch));
        }
    }

    Err(DriveSubstError::NoAvailableDrive)
}

// Stubs for non-Windows platforms
#[cfg(not(windows))]
pub fn create_drive_substitution(_drive: &str, _target: &str) -> Result<(), DriveSubstError> {
    Err(DriveSubstError::CreateFailed(
        "drive substitution is only available on Windows".to_string(),
    ))
}

#[cfg(not(windows))]
pub fn remove_drive_substitution(_drive: &str) -> Result<(), DriveSubstError> {
    Err(DriveSubstError::RemoveFailed(
        "drive substitution is only available on Windows".to_string(),
    ))
}

#[cfg(not(windows))]
pub fn find_available_subst_drive(_exclude: &[char]) -> Result<String, DriveSubstError> {
    Err(DriveSubstError::NoAvailableDrive)
}
