// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Token hardening for Windows sandbox.
//!
//! Provides restricted token creation with dangerous privileges removed
//! and low-integrity label assignment for defense-in-depth isolation.

#![deny(clippy::unwrap_used, clippy::expect_used)]

/// Errors from token operations.
#[derive(Debug, thiserror::Error)]
pub enum TokenError {
    #[error("failed to open process token: {0}")]
    OpenToken(String),
    #[error("failed to create restricted token: {0}")]
    CreateRestricted(String),
    #[error("failed to set token information: {0}")]
    SetInfo(String),
    #[error("failed to get token information: {0}")]
    GetInfo(String),
    #[error("failed to adjust token privileges: {0}")]
    AdjustPrivileges(String),
    #[error("privilege lookup failed: {0}")]
    LookupPrivilege(String),
    #[error("not available on this platform")]
    NotSupported,
}

/// Information about a single privilege on a token.
#[derive(Debug, Clone)]
pub struct PrivilegeInfo {
    /// The privilege name (e.g., "SeDebugPrivilege").
    pub name: String,
    /// Whether the privilege is currently enabled.
    pub enabled: bool,
}

/// RAII wrapper for a Windows HANDLE that closes on drop.
#[cfg(windows)]
pub struct OwnedHandle(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl OwnedHandle {
    /// Create a new OwnedHandle wrapping the given raw HANDLE.
    pub fn new(handle: windows_sys::Win32::Foundation::HANDLE) -> Self {
        Self(handle)
    }

    /// Get the raw HANDLE value.
    pub fn raw(&self) -> windows_sys::Win32::Foundation::HANDLE {
        self.0
    }
}

#[cfg(windows)]
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(self.0);
            }
        }
    }
}

// SAFETY: HANDLE values can be used across threads on Windows.
#[cfg(windows)]
unsafe impl Send for OwnedHandle {}
#[cfg(windows)]
unsafe impl Sync for OwnedHandle {}

#[cfg(windows)]
mod windows_impl {
    use super::*;
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::{HANDLE, LUID};
    use windows_sys::Win32::Security::{
        CreateRestrictedToken, DISABLE_MAX_PRIVILEGE, GetTokenInformation, LUID_AND_ATTRIBUTES,
        LookupPrivilegeNameW, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED,
        SE_PRIVILEGE_ENABLED_BY_DEFAULT, SID_AND_ATTRIBUTES, SetTokenInformation,
        TOKEN_ADJUST_DEFAULT, TOKEN_ADJUST_PRIVILEGES, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE,
        TOKEN_MANDATORY_LABEL, TOKEN_PRIVILEGES, TOKEN_QUERY, TokenIntegrityLevel, TokenPrivileges,
    };
    use windows_sys::Win32::System::Threading::OpenProcessToken;

    /// Well-known dangerous privileges that should be removed from sandbox tokens.
    const DANGEROUS_PRIVILEGES: &[&str] = &[
        "SeDebugPrivilege",
        "SeLoadDriverPrivilege",
        "SeTcbPrivilege",
        "SeAssignPrimaryTokenPrivilege",
        "SeBackupPrivilege",
        "SeRestorePrivilege",
        "SeTakeOwnershipPrivilege",
        "SeImpersonatePrivilege",
    ];

    /// The Low integrity SID: S-1-16-4096
    /// Structure: revision=1, sub-authority count=1, authority={0,0,0,0,0,16},
    /// sub-authority={4096}
    const LOW_INTEGRITY_SID: [u8; 12] = [
        0x01, // Revision
        0x01, // SubAuthorityCount
        0x00, 0x00, 0x00, 0x00, 0x00,
        0x10, // IdentifierAuthority (SECURITY_MANDATORY_LABEL_AUTHORITY = {0,0,0,0,0,16})
        0x00, 0x10, 0x00,
        0x00, // SubAuthority[0] = 4096 (SECURITY_MANDATORY_LOW_RID) in little-endian
    ];

    /// SECURITY_MANDATORY_LOW_RID value.
    pub const SECURITY_MANDATORY_LOW_RID: u32 = 0x1000;

    /// Create a restricted token from the current process token.
    ///
    /// Uses `CreateRestrictedToken` with `DISABLE_MAX_PRIVILEGE` to remove
    /// most privileges. This produces a token suitable for running sandboxed
    /// processes with minimal capabilities.
    ///
    /// # Returns
    /// An `OwnedHandle` wrapping the restricted token. The token must be
    /// closed when no longer needed (handled automatically by `OwnedHandle`'s
    /// `Drop` implementation).
    pub fn create_restricted_token() -> Result<OwnedHandle, TokenError> {
        let mut process_token: HANDLE = std::ptr::null_mut();

        // Open current process token with necessary access rights
        let result = unsafe {
            OpenProcessToken(
                windows_sys::Win32::System::Threading::GetCurrentProcess(),
                TOKEN_DUPLICATE
                    | TOKEN_ASSIGN_PRIMARY
                    | TOKEN_QUERY
                    | TOKEN_ADJUST_PRIVILEGES
                    | TOKEN_ADJUST_DEFAULT,
                &mut process_token,
            )
        };

        if result == 0 {
            return Err(TokenError::OpenToken(format!(
                "OpenProcessToken failed: {}",
                std::io::Error::last_os_error()
            )));
        }

        let process_token = OwnedHandle::new(process_token);

        // Create a restricted token with DISABLE_MAX_PRIVILEGE
        // This removes all privileges except SeChangeNotifyPrivilege
        let mut restricted_token: HANDLE = std::ptr::null_mut();

        let result = unsafe {
            CreateRestrictedToken(
                process_token.raw(),
                DISABLE_MAX_PRIVILEGE,
                0,                // number of SIDs to disable
                std::ptr::null(), // SIDs to disable
                0,                // number of privileges to delete
                std::ptr::null(), // privileges to delete
                0,                // number of restricting SIDs
                std::ptr::null(), // restricting SIDs
                &mut restricted_token,
            )
        };

        if result == 0 {
            return Err(TokenError::CreateRestricted(format!(
                "CreateRestrictedToken failed: {}",
                std::io::Error::last_os_error()
            )));
        }

        Ok(OwnedHandle::new(restricted_token))
    }

    /// Set the integrity level of a token to Low.
    ///
    /// Uses `SetTokenInformation` with `TokenIntegrityLevel` to assign the
    /// Low integrity label (S-1-16-4096). Processes running with this token
    /// cannot write to objects with higher integrity levels.
    ///
    /// # Safety
    /// `token` must be a valid token handle opened with permission to adjust
    /// token default information.
    pub unsafe fn set_low_integrity(token: HANDLE) -> Result<(), TokenError> {
        let mut label = TOKEN_MANDATORY_LABEL {
            Label: SID_AND_ATTRIBUTES {
                Sid: LOW_INTEGRITY_SID.as_ptr() as *mut c_void,
                Attributes: 0x00000020, // SE_GROUP_INTEGRITY
            },
        };

        let result = unsafe {
            SetTokenInformation(
                token,
                TokenIntegrityLevel,
                &mut label as *mut TOKEN_MANDATORY_LABEL as *const c_void,
                std::mem::size_of::<TOKEN_MANDATORY_LABEL>() as u32
                    + std::mem::size_of_val(&LOW_INTEGRITY_SID) as u32,
            )
        };

        if result == 0 {
            return Err(TokenError::SetInfo(format!(
                "SetTokenInformation(TokenIntegrityLevel) failed: {}",
                std::io::Error::last_os_error()
            )));
        }

        Ok(())
    }

    /// Query all privileges on a token and return them as a list.
    ///
    /// Useful for testing to verify that dangerous privileges have been removed
    /// from a restricted token.
    ///
    /// # Safety
    /// `token` must be a valid token handle opened with `TOKEN_QUERY`.
    pub unsafe fn query_privileges(token: HANDLE) -> Result<Vec<PrivilegeInfo>, TokenError> {
        // First call to determine required buffer size
        let mut needed: u32 = 0;
        let _ = unsafe {
            GetTokenInformation(token, TokenPrivileges, std::ptr::null_mut(), 0, &mut needed)
        };

        if needed == 0 {
            return Err(TokenError::GetInfo(
                "GetTokenInformation returned 0 bytes needed".to_string(),
            ));
        }

        // Allocate buffer and retrieve privileges
        let mut buffer: Vec<u8> = vec![0u8; needed as usize];
        let result = unsafe {
            GetTokenInformation(
                token,
                TokenPrivileges,
                buffer.as_mut_ptr() as *mut c_void,
                needed,
                &mut needed,
            )
        };

        if result == 0 {
            return Err(TokenError::GetInfo(format!(
                "GetTokenInformation(TokenPrivileges) failed: {}",
                std::io::Error::last_os_error()
            )));
        }

        // Parse the TOKEN_PRIVILEGES structure
        let token_privs = unsafe { &*(buffer.as_ptr() as *const TOKEN_PRIVILEGES) };
        let count = token_privs.PrivilegeCount as usize;

        // The Privileges array in TOKEN_PRIVILEGES has a declared size of 1,
        // but the actual data continues beyond it. Use pointer arithmetic.
        let privs_ptr = &token_privs.Privileges as *const LUID_AND_ATTRIBUTES;

        let mut result_privs = Vec::with_capacity(count);

        for i in 0..count {
            let priv_entry = unsafe { &*privs_ptr.add(i) };
            let name = lookup_privilege_name(&priv_entry.Luid)?;
            let enabled = (priv_entry.Attributes
                & (SE_PRIVILEGE_ENABLED | SE_PRIVILEGE_ENABLED_BY_DEFAULT))
                != 0;

            result_privs.push(PrivilegeInfo { name, enabled });
        }

        Ok(result_privs)
    }

    /// Query the integrity level of a token.
    ///
    /// Returns the integrity level RID (e.g., 0x1000 for Low, 0x2000 for Medium).
    ///
    /// # Safety
    /// `token` must be a valid token handle opened with `TOKEN_QUERY`.
    pub unsafe fn query_integrity_level(token: HANDLE) -> Result<u32, TokenError> {
        // First call to get buffer size
        let mut needed: u32 = 0;
        let _ = unsafe {
            GetTokenInformation(
                token,
                TokenIntegrityLevel,
                std::ptr::null_mut(),
                0,
                &mut needed,
            )
        };

        if needed == 0 {
            return Err(TokenError::GetInfo(
                "GetTokenInformation returned 0 bytes needed for integrity level".to_string(),
            ));
        }

        let mut buffer: Vec<u8> = vec![0u8; needed as usize];
        let result = unsafe {
            GetTokenInformation(
                token,
                TokenIntegrityLevel,
                buffer.as_mut_ptr() as *mut c_void,
                needed,
                &mut needed,
            )
        };

        if result == 0 {
            return Err(TokenError::GetInfo(format!(
                "GetTokenInformation(TokenIntegrityLevel) failed: {}",
                std::io::Error::last_os_error()
            )));
        }

        // Parse TOKEN_MANDATORY_LABEL
        let label = unsafe { &*(buffer.as_ptr() as *const TOKEN_MANDATORY_LABEL) };
        let sid = label.Label.Sid;

        // The integrity level is the last sub-authority of the SID.
        // SID structure: revision (1 byte), sub-authority count (1 byte),
        // authority (6 bytes), then sub-authorities (4 bytes each).
        let sub_authority_count = unsafe { *(sid as *const u8).add(1) } as usize;
        if sub_authority_count == 0 {
            return Err(TokenError::GetInfo(
                "integrity SID has no sub-authorities".to_string(),
            ));
        }

        // Sub-authorities start at offset 8 (after revision + count + authority)
        let sub_auth_ptr =
            unsafe { (sid as *const u8).add(8 + (sub_authority_count - 1) * 4) as *const u32 };
        let integrity_level = unsafe { *sub_auth_ptr };

        Ok(integrity_level)
    }

    /// Check if a token has a specific privilege by name.
    ///
    /// Returns `true` if the privilege is present (regardless of whether it is
    /// currently enabled), `false` otherwise.
    ///
    /// # Safety
    /// `token` must be a valid token handle opened with `TOKEN_QUERY`.
    pub unsafe fn has_privilege(token: HANDLE, privilege_name: &str) -> Result<bool, TokenError> {
        let privs = unsafe { query_privileges(token)? };
        Ok(privs.iter().any(|p| p.name == privilege_name))
    }

    /// Look up a privilege name from a LUID.
    fn lookup_privilege_name(luid: &LUID) -> Result<String, TokenError> {
        let mut name_buf = [0u16; 256];
        let mut name_len = name_buf.len() as u32;

        let result = unsafe {
            LookupPrivilegeNameW(std::ptr::null(), luid, name_buf.as_mut_ptr(), &mut name_len)
        };

        if result == 0 {
            return Err(TokenError::LookupPrivilege(format!(
                "LookupPrivilegeNameW failed: {}",
                std::io::Error::last_os_error()
            )));
        }

        Ok(String::from_utf16_lossy(&name_buf[..name_len as usize]))
    }

    /// Look up a privilege LUID from a name.
    pub fn lookup_privilege_value(privilege_name: &str) -> Result<LUID, TokenError> {
        let wide_name: Vec<u16> = privilege_name.encode_utf16().chain(std::iter::once(0)).collect();
        let mut luid: LUID = LUID {
            LowPart: 0,
            HighPart: 0,
        };

        let result =
            unsafe { LookupPrivilegeValueW(std::ptr::null(), wide_name.as_ptr(), &mut luid) };

        if result == 0 {
            return Err(TokenError::LookupPrivilege(format!(
                "LookupPrivilegeValueW({}) failed: {}",
                privilege_name,
                std::io::Error::last_os_error()
            )));
        }

        Ok(luid)
    }

    /// List the names of dangerous privileges that the token hardening flow removes.
    pub fn dangerous_privilege_names() -> &'static [&'static str] {
        DANGEROUS_PRIVILEGES
    }
}

#[cfg(windows)]
pub use windows_impl::*;

// ── Non-Windows stubs ───────────────────────────────────────────────────────

#[cfg(not(windows))]
pub fn create_restricted_token() -> Result<(), TokenError> {
    Err(TokenError::NotSupported)
}

#[cfg(not(windows))]
pub fn set_low_integrity(_token: u64) -> Result<(), TokenError> {
    Err(TokenError::NotSupported)
}

#[cfg(not(windows))]
pub fn query_privileges(_token: u64) -> Result<Vec<PrivilegeInfo>, TokenError> {
    Err(TokenError::NotSupported)
}

#[cfg(not(windows))]
pub fn query_integrity_level(_token: u64) -> Result<u32, TokenError> {
    Err(TokenError::NotSupported)
}

#[cfg(not(windows))]
pub fn has_privilege(_token: u64, _privilege_name: &str) -> Result<bool, TokenError> {
    Err(TokenError::NotSupported)
}

#[cfg(not(windows))]
pub fn dangerous_privilege_names() -> &'static [&'static str] {
    &[]
}
