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
    /// The caller asked to operate on a drive letter outside the range
    /// `find_available_subst_drive` can allocate. Refused rather than
    /// attempted: `DefineDosDeviceW` is LOGON-SESSION-WIDE, so removing a
    /// real drive takes it away from every process on the desktop.
    #[error(
        "refusing to touch drive {drive}: outside the sandbox-allocatable range G:-S:.          DefineDosDeviceW is logon-session-wide, so this would affect every process"
    )]
    DriveOutsideSandboxRange { drive: String },
    #[error("no available drive letter")]
    NoAvailableDrive,
}

/// Refuse any drive letter the sandbox allocator would never hand out.
///
/// `DefineDosDeviceW` does NOT create a per-process mapping — it mutates the
/// logon session's DOS device namespace, so a removal is visible to EVERY
/// process on the desktop. `remove_drive_substitution` is reached from
/// `orphan_cleanup::cleanup_session` with a drive letter read back from a
/// persisted session record; a stale, corrupted, or hand-edited record naming a
/// REAL drive would therefore unmount it machine-wide. On a developer box whose
/// toolchain lives on that drive, every running process backed by it — editors,
/// shells, agents — loses its image and dies.
///
/// That is not hypothetical: this repository has already destroyed the host's
/// `D:` once through the sibling per-process device-map path, which is why
/// `device_map_per_process::remove_symlink_if_present` grew an equivalent
/// `RefusedGlobalSymlinkDeletion` guard. This is the same defence, applied at
/// the one chokepoint every mutation of the session namespace passes through.
///
/// The range mirrors `find_available_subst_drive` exactly (G: through S:).
#[cfg(windows)]
fn ensure_sandbox_allocatable(drive: &str) -> Result<(), DriveSubstError> {
    let refuse = || DriveSubstError::DriveOutsideSandboxRange {
        drive: drive.to_string(),
    };
    let bytes = drive.as_bytes();
    if bytes.len() != 2 || bytes[1] != b':' {
        return Err(refuse());
    }
    let letter = bytes[0].to_ascii_uppercase();
    if !(b'G'..=b'S').contains(&letter) {
        return Err(refuse());
    }
    Ok(())
}

/// Create a drive substitution mapping.
///
/// Maps `drive` (e.g., `"S:"`) to `target` (e.g., `"Z:\\branches\\default"`).
/// This is equivalent to `subst S: Z:\branches\default` from the command line.
#[cfg(windows)]
pub fn create_drive_substitution(drive: &str, target: &str) -> Result<(), DriveSubstError> {
    use windows_sys::Win32::Storage::FileSystem::DefineDosDeviceW;

    ensure_sandbox_allocatable(drive)?;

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
    use windows_sys::Win32::Storage::FileSystem::{DDD_REMOVE_DEFINITION, DefineDosDeviceW};

    ensure_sandbox_allocatable(drive)?;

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

#[cfg(all(test, windows))]
mod guard_tests {
    use super::*;

    /// The exact real-world failure: a persisted session record naming a REAL
    /// drive must never reach `DefineDosDeviceW(DDD_REMOVE_DEFINITION, ...)`.
    ///
    /// `orphan_cleanup::cleanup_session` passes `record.sandbox_drive` straight
    /// through, so a stale or corrupted record naming `C:`/`D:` would unmount
    /// that drive for the whole logon session and kill every process whose image
    /// lives on it. Asserting on the DESTRUCTIVE entry point, not just the
    /// helper, is what makes this a regression test rather than a unit test.
    #[test]
    fn removal_refuses_real_drives() {
        for drive in ["C:", "D:", "Z:", "A:"] {
            let error = remove_drive_substitution(drive)
                .expect_err("removing a non-sandbox drive must be refused, not attempted");
            assert!(
                matches!(error, DriveSubstError::DriveOutsideSandboxRange { .. }),
                "{drive} must be refused by the range guard, got {error:?}"
            );
        }
    }

    /// The guard must not break the feature: every letter the allocator can
    /// hand out has to remain operable, or sandboxes stop working entirely.
    #[test]
    fn allocatable_range_matches_the_allocator() {
        for letter in b'G'..=b'S' {
            let drive = format!("{}:", letter as char);
            assert!(
                ensure_sandbox_allocatable(&drive).is_ok(),
                "{drive} is allocatable by find_available_subst_drive and must stay operable"
            );
        }
        // Just outside the range on both sides.
        for drive in ["F:", "T:"] {
            assert!(
                ensure_sandbox_allocatable(drive).is_err(),
                "{drive} is outside G:-S:"
            );
        }
    }

    /// Malformed input must fail closed rather than reach the Win32 call.
    #[test]
    fn malformed_drive_specs_are_refused() {
        for drive in ["", "D", "DD:", "d:\\", ":"] {
            assert!(
                ensure_sandbox_allocatable(drive).is_err(),
                "{drive:?} is not a bare sandbox drive spec and must be refused"
            );
        }
        // Lower case within range is still a legitimate spelling.
        assert!(ensure_sandbox_allocatable("r:").is_ok());
    }
}
