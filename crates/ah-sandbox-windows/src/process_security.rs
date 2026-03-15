// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Process object DACL management for Windows sandbox.
//!
//! Provides restrictive DACL assignment on process objects to limit which
//! security principals can access the sandboxed process. This scopes process
//! access to the session identity (AppContainer SID or specific user SID),
//! the launching user, and SYSTEM.

#![deny(clippy::unwrap_used, clippy::expect_used)]

/// Errors from process security operations.
#[derive(Debug, thiserror::Error)]
pub enum SecurityError {
    #[error("failed to set process DACL: {0}")]
    SetDacl(String),
    #[error("failed to initialize ACL: {0}")]
    InitAcl(String),
    #[error("failed to add ACE: {0}")]
    AddAce(String),
    #[error("failed to get current user SID: {0}")]
    GetUserSid(String),
    #[error("not available on this platform")]
    NotSupported,
}

#[cfg(windows)]
mod windows_impl {
    use super::*;
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Security::{
        ACL, AddAccessAllowedAce, GetLengthSid, GetTokenInformation, InitializeAcl,
        ACL_REVISION, PSID, TOKEN_QUERY, TOKEN_USER, TokenUser,
    };
    use windows_sys::Win32::Security::Authorization::{
        SE_KERNEL_OBJECT, SetSecurityInfo,
    };
    use windows_sys::Win32::System::Threading::OpenProcessToken;

    /// DACL_SECURITY_INFORMATION flag for SetSecurityInfo.
    const DACL_SECURITY_INFORMATION: u32 = 0x00000004;

    /// PROCESS_QUERY_LIMITED_INFORMATION access right.
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    /// SYNCHRONIZE access right.
    const SYNCHRONIZE: u32 = 0x00100000;
    /// PROCESS_TERMINATE access right.
    const PROCESS_TERMINATE: u32 = 0x0001;
    /// PROCESS_ALL_ACCESS (Windows Vista+).
    pub const PROCESS_ALL_ACCESS: u32 = 0x001FFFFF;
    /// GENERIC_ALL access.
    const GENERIC_ALL: u32 = 0x10000000;

    /// Well-known SYSTEM SID: S-1-5-18
    const SYSTEM_SID: [u8; 12] = [
        0x01, // Revision
        0x01, // SubAuthorityCount
        0x00, 0x00, 0x00, 0x00, 0x00, 0x05, // SECURITY_NT_AUTHORITY
        0x12, 0x00, 0x00, 0x00, // SubAuthority[0] = 18 (SECURITY_LOCAL_SYSTEM_RID)
    ];

    /// Set a restrictive DACL on a process object.
    ///
    /// The DACL grants:
    /// - PROCESS_ALL_ACCESS to SYSTEM
    /// - PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE | PROCESS_TERMINATE to
    ///   each SID in `allowed_sids`
    ///
    /// All other access is implicitly denied. This prevents other processes
    /// (even those running as the same user) from fully inspecting or
    /// manipulating the sandboxed process.
    ///
    /// # Arguments
    /// * `process` - Handle to the process whose DACL should be set.
    /// * `allowed_sids` - SIDs that should receive limited access. These are
    ///   typically the session identity SID and the launching user's SID.
    pub fn set_process_dacl(
        process: HANDLE,
        allowed_sids: &[&[u8]],
    ) -> Result<(), SecurityError> {
        // Calculate ACL size:
        // Base ACL header: size_of::<ACL>()
        // For each ACE: sizeof(ACCESS_ALLOWED_ACE) - sizeof(u32) + GetLengthSid(sid)
        // ACCESS_ALLOWED_ACE is: u8 AceType + u8 AceFlags + u16 AceSize + u32 Mask + u32 SidStart
        // = 12 bytes total header, minus 4 for SidStart that overlaps with SID = 8 + SID length
        const ACE_HEADER_SIZE: usize = 8; // ACCESS_ALLOWED_ACE minus the SID part

        let system_sid = SYSTEM_SID.as_ptr() as PSID;
        let system_sid_len = unsafe { GetLengthSid(system_sid) } as usize;

        let mut acl_size = std::mem::size_of::<ACL>();

        // ACE for SYSTEM (full access)
        acl_size += ACE_HEADER_SIZE + system_sid_len;

        // ACEs for each allowed SID (limited access)
        for sid_bytes in allowed_sids {
            let sid_len = unsafe { GetLengthSid(sid_bytes.as_ptr() as PSID) } as usize;
            acl_size += ACE_HEADER_SIZE + sid_len;
        }

        // Align to DWORD boundary
        acl_size = (acl_size + 3) & !3;

        // Allocate ACL buffer
        let mut acl_buf: Vec<u8> = vec![0u8; acl_size];
        let acl_ptr = acl_buf.as_mut_ptr() as *mut ACL;

        // Initialize ACL
        let result = unsafe { InitializeAcl(acl_ptr, acl_size as u32, ACL_REVISION) };
        if result == 0 {
            return Err(SecurityError::InitAcl(format!(
                "InitializeAcl failed: {}",
                std::io::Error::last_os_error()
            )));
        }

        // Add SYSTEM ACE with full access
        let result = unsafe {
            AddAccessAllowedAce(acl_ptr, ACL_REVISION, GENERIC_ALL, system_sid)
        };
        if result == 0 {
            return Err(SecurityError::AddAce(format!(
                "AddAccessAllowedAce (SYSTEM) failed: {}",
                std::io::Error::last_os_error()
            )));
        }

        // Add ACEs for each allowed SID with limited access
        let limited_access =
            PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE | PROCESS_TERMINATE;

        for sid_bytes in allowed_sids {
            let result = unsafe {
                AddAccessAllowedAce(
                    acl_ptr,
                    ACL_REVISION,
                    limited_access,
                    sid_bytes.as_ptr() as PSID,
                )
            };
            if result == 0 {
                return Err(SecurityError::AddAce(format!(
                    "AddAccessAllowedAce (allowed SID) failed: {}",
                    std::io::Error::last_os_error()
                )));
            }
        }

        // Apply the DACL to the process
        let win_err = unsafe {
            SetSecurityInfo(
                process,
                SE_KERNEL_OBJECT,
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                acl_ptr as *const ACL,
                std::ptr::null(),
            )
        };

        if win_err != 0 {
            return Err(SecurityError::SetDacl(format!(
                "SetSecurityInfo failed: error code {}",
                win_err
            )));
        }

        Ok(())
    }

    /// Get the SID of the current process user.
    ///
    /// Opens the current process token and extracts the user SID.
    /// Returns the SID as raw bytes.
    pub fn get_current_user_sid() -> Result<Vec<u8>, SecurityError> {
        let mut token: HANDLE = std::ptr::null_mut();
        let result = unsafe {
            OpenProcessToken(
                windows_sys::Win32::System::Threading::GetCurrentProcess(),
                TOKEN_QUERY,
                &mut token,
            )
        };

        if result == 0 {
            return Err(SecurityError::GetUserSid(format!(
                "OpenProcessToken failed: {}",
                std::io::Error::last_os_error()
            )));
        }

        let _token_guard = crate::token::OwnedHandle::new(token);

        // Query TOKEN_USER
        let mut needed: u32 = 0;
        let _ = unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                std::ptr::null_mut(),
                0,
                &mut needed,
            )
        };

        if needed == 0 {
            return Err(SecurityError::GetUserSid(
                "GetTokenInformation returned 0 bytes needed".to_string(),
            ));
        }

        let mut buffer: Vec<u8> = vec![0u8; needed as usize];
        let result = unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                buffer.as_mut_ptr() as *mut c_void,
                needed,
                &mut needed,
            )
        };

        if result == 0 {
            return Err(SecurityError::GetUserSid(format!(
                "GetTokenInformation(TokenUser) failed: {}",
                std::io::Error::last_os_error()
            )));
        }

        let token_user = unsafe { &*(buffer.as_ptr() as *const TOKEN_USER) };
        let sid = token_user.User.Sid;
        let sid_len = unsafe { GetLengthSid(sid) } as usize;

        let mut sid_bytes = vec![0u8; sid_len];
        unsafe {
            std::ptr::copy_nonoverlapping(sid as *const u8, sid_bytes.as_mut_ptr(), sid_len);
        }

        Ok(sid_bytes)
    }
}

#[cfg(windows)]
pub use windows_impl::*;

// ── Non-Windows stubs ───────────────────────────────────────────────────────

#[cfg(not(windows))]
pub fn set_process_dacl(
    _process: u64,
    _allowed_sids: &[&[u8]],
) -> Result<(), SecurityError> {
    Err(SecurityError::NotSupported)
}

#[cfg(not(windows))]
pub fn get_current_user_sid() -> Result<Vec<u8>, SecurityError> {
    Err(SecurityError::NotSupported)
}
