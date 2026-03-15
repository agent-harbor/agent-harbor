// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AppContainer profile management for Windows sandbox.
//!
//! Provides per-session AppContainer profile creation and teardown using
//! `CreateAppContainerProfile`, `DeleteAppContainerProfile`, and
//! `DeriveAppContainerSidFromAppContainerName`.
//!
//! AppContainers provide a strong OS-level isolation boundary that restricts
//! a process's access to only explicitly granted capabilities.

#![deny(clippy::unwrap_used, clippy::expect_used)]

/// Errors from AppContainer operations.
#[derive(Debug, thiserror::Error)]
pub enum AppContainerError {
    #[error("failed to create AppContainer profile: {0}")]
    CreateProfile(String),
    #[error("failed to delete AppContainer profile: {0}")]
    DeleteProfile(String),
    #[error("failed to derive AppContainer SID: {0}")]
    DeriveSid(String),
    #[error("not available on this platform")]
    NotSupported,
}

/// An AppContainer profile with its name and SID.
#[derive(Debug, Clone)]
pub struct AppContainerProfile {
    /// The profile name used to create/identify this AppContainer.
    pub name: String,
    /// The AppContainer SID as raw bytes.
    pub sid: Vec<u8>,
}

#[cfg(windows)]
mod windows_impl {
    use super::*;
    use windows_sys::Win32::Foundation::S_OK;
    use windows_sys::Win32::Security::{FreeSid, GetLengthSid, PSID};
    use windows_sys::Win32::Security::Isolation::{
        CreateAppContainerProfile, DeleteAppContainerProfile,
        DeriveAppContainerSidFromAppContainerName,
    };

    /// HRESULT indicating the AppContainer profile already exists.
    /// HRESULT_FROM_WIN32(ERROR_ALREADY_EXISTS) = 0x800700B7
    const HRESULT_ALREADY_EXISTS: i32 = -2147024713i32; // 0x800700B7 as i32

    /// Create a per-session AppContainer profile.
    ///
    /// The profile name is derived from the session ID with a prefix to avoid
    /// collisions with system or user profiles. If the profile already exists
    /// (e.g., from a previous unclean shutdown), it is deleted and recreated.
    ///
    /// # Arguments
    /// * `session_id` - A unique session identifier used to construct the
    ///   profile name.
    ///
    /// # Returns
    /// An `AppContainerProfile` containing the profile name and SID.
    pub fn create_appcontainer_profile(
        session_id: &str,
    ) -> Result<AppContainerProfile, AppContainerError> {
        let profile_name = format!("ah-sandbox-{session_id}");
        let display_name = format!("Agent Harbor Sandbox ({session_id})");
        let description = "Agent Harbor sandboxed process container";

        let name_wide: Vec<u16> = profile_name
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let display_wide: Vec<u16> = display_name
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let desc_wide: Vec<u16> = description
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();

        let mut sid: PSID = std::ptr::null_mut();

        let hr = unsafe {
            CreateAppContainerProfile(
                name_wide.as_ptr(),
                display_wide.as_ptr(),
                desc_wide.as_ptr(),
                std::ptr::null(),
                0,
                &mut sid,
            )
        };

        if hr == HRESULT_ALREADY_EXISTS {
            // Profile already exists — delete and retry
            let _ = delete_appcontainer_profile(&profile_name);
            let hr2 = unsafe {
                CreateAppContainerProfile(
                    name_wide.as_ptr(),
                    display_wide.as_ptr(),
                    desc_wide.as_ptr(),
                    std::ptr::null(),
                    0,
                    &mut sid,
                )
            };

            if hr2 != S_OK {
                return Err(AppContainerError::CreateProfile(format!(
                    "CreateAppContainerProfile failed after retry: HRESULT 0x{:08X}",
                    hr2 as u32
                )));
            }
        } else if hr != S_OK {
            return Err(AppContainerError::CreateProfile(format!(
                "CreateAppContainerProfile failed: HRESULT 0x{:08X}",
                hr as u32
            )));
        }

        // Copy the SID bytes
        let sid_bytes = copy_sid_bytes(sid);

        // Free the SID allocated by CreateAppContainerProfile
        unsafe {
            FreeSid(sid);
        }

        Ok(AppContainerProfile {
            name: profile_name,
            sid: sid_bytes,
        })
    }

    /// Delete an AppContainer profile.
    ///
    /// Removes the profile and all associated state. This should be called
    /// during session teardown. If the profile does not exist, this is a no-op
    /// (returns `Ok`).
    pub fn delete_appcontainer_profile(
        profile_name: &str,
    ) -> Result<(), AppContainerError> {
        let name_wide: Vec<u16> = profile_name
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();

        let hr = unsafe { DeleteAppContainerProfile(name_wide.as_ptr()) };

        if hr != S_OK {
            // E_INVALIDARG (0x80070057) often means profile doesn't exist
            // HRESULT_FROM_WIN32(ERROR_NOT_FOUND) = 0x80070490
            let hr_u32 = hr as u32;
            if hr_u32 == 0x80070490 || hr_u32 == 0x80070057 {
                // Profile doesn't exist, treat as success
                return Ok(());
            }
            return Err(AppContainerError::DeleteProfile(format!(
                "DeleteAppContainerProfile failed: HRESULT 0x{:08X}",
                hr_u32
            )));
        }

        Ok(())
    }

    /// Derive the AppContainer SID from a profile name without creating the profile.
    ///
    /// This always succeeds regardless of whether the profile exists, because
    /// the SID derivation is purely algorithmic.
    ///
    /// # Returns
    /// The SID as raw bytes.
    pub fn derive_appcontainer_sid(
        profile_name: &str,
    ) -> Result<Vec<u8>, AppContainerError> {
        let name_wide: Vec<u16> = profile_name
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();

        let mut sid: PSID = std::ptr::null_mut();

        let hr = unsafe {
            DeriveAppContainerSidFromAppContainerName(name_wide.as_ptr(), &mut sid)
        };

        if hr != S_OK {
            return Err(AppContainerError::DeriveSid(format!(
                "DeriveAppContainerSidFromAppContainerName failed: HRESULT 0x{:08X}",
                hr as u32
            )));
        }

        let sid_bytes = copy_sid_bytes(sid);

        unsafe {
            FreeSid(sid);
        }

        Ok(sid_bytes)
    }

    /// Copy a SID's raw bytes into a Vec.
    fn copy_sid_bytes(sid: PSID) -> Vec<u8> {
        let sid_len = unsafe { GetLengthSid(sid) } as usize;
        let mut bytes = vec![0u8; sid_len];
        unsafe {
            std::ptr::copy_nonoverlapping(sid as *const u8, bytes.as_mut_ptr(), sid_len);
        }
        bytes
    }
}

#[cfg(windows)]
pub use windows_impl::*;

// ── Non-Windows stubs ───────────────────────────────────────────────────────

#[cfg(not(windows))]
pub fn create_appcontainer_profile(
    _session_id: &str,
) -> Result<AppContainerProfile, AppContainerError> {
    Err(AppContainerError::NotSupported)
}

#[cfg(not(windows))]
pub fn delete_appcontainer_profile(
    _profile_name: &str,
) -> Result<(), AppContainerError> {
    Err(AppContainerError::NotSupported)
}

#[cfg(not(windows))]
pub fn derive_appcontainer_sid(
    _profile_name: &str,
) -> Result<Vec<u8>, AppContainerError> {
    Err(AppContainerError::NotSupported)
}
