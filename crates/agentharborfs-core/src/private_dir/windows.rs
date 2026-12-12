// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! [`AclPlatform`] on the Windows security API.
//!
//! The FFI follows `ah-windows-updater`'s `win::files` (`current_user_sid`,
//! `verify_dir_security`, `create_private_dir`), which creates and checks
//! the same private ACL.

use super::{ACCESS_ALLOWED, ACCESS_DENIED, AceFacts, AclPlatform, ObjectKind, SecurityFacts};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use windows_sys::Win32::Foundation::{ERROR_SUCCESS, HANDLE, HLOCAL, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
    SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
    DACL_SECURITY_INFORMATION, GetAce, GetAclInformation, GetSecurityDescriptorControl,
    GetTokenInformation, OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PSID, SE_DACL_PROTECTED, SECURITY_ATTRIBUTES, SetKernelObjectSecurity,
    TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateDirectoryW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
    FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE, READ_CONTROL, WRITE_DAC,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// The Windows security API, judging for the user this process runs as.
pub(crate) struct WindowsAcl {
    /// Judge as this SID instead of the process's own user. Only tests set
    /// it: an account other than the owner cannot be created without
    /// privileges, so the real-ACL refusal test judges as another SID.
    as_user: Option<String>,
}

impl WindowsAcl {
    /// Judge for the user this process runs as.
    pub(crate) fn current_user() -> Self {
        Self { as_user: None }
    }

    /// Judge as `user_sid`, whatever this process runs as (tests).
    #[cfg(test)]
    pub(crate) fn judging_as(user_sid: &str) -> Self {
        Self {
            as_user: Some(user_sid.to_string()),
        }
    }
}

impl AclPlatform for WindowsAcl {
    type Object = File;

    fn user_sid(&self) -> io::Result<String> {
        match &self.as_user {
            Some(sid) => Ok(sid.clone()),
            None => current_user_sid(),
        }
    }

    fn create_dir_with_sddl(&self, path: &Path, sddl: &str) -> io::Result<()> {
        let descriptor = Descriptor::from_sddl(sddl)?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.as_ptr(),
            bInheritHandle: 0,
        };
        let wide = crate::win_host_object::long_path_wide(path);
        // SAFETY: a NUL-terminated path and security attributes whose
        // descriptor lives until `descriptor` is dropped, after the call.
        if unsafe { CreateDirectoryW(wide.as_ptr(), &attributes) } == 0 {
            // `ERROR_ALREADY_EXISTS` → `AlreadyExists`, `ERROR_PATH_NOT_FOUND`
            // → `NotFound`: the two kinds the policy acts on.
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn open_no_follow(&self, path: &Path) -> io::Result<File> {
        // `READ_CONTROL` reads the owner and DACL, `WRITE_DAC` replaces the
        // DACL, `FILE_READ_ATTRIBUTES` tells a directory from a link.
        //
        // `FILE_TRAVERSE` and no `FILE_SHARE_DELETE`: while the handle is
        // open, nobody can rename or delete the directory, so the name keeps
        // naming this object. It takes both. Windows checks and records a
        // handle's share mode only when the handle was opened to read or
        // execute (traverse) data, to write data, or to delete. A handle with
        // just the three rights above leaves its share mode unrecorded, and
        // a later rename succeeds. See IoCheckShareAccess:
        // <https://learn.microsoft.com/windows-hardware/drivers/ddi/wdm/nf-wdm-iocheckshareaccess>.
        // Other processes holding the same directory this way share read and
        // write, so they do not lock each other out.
        let open = |access: u32| {
            OpenOptions::new()
                .access_mode(access)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .open(path)
        };
        match open(FILE_TRAVERSE | READ_CONTROL | WRITE_DAC | FILE_READ_ATTRIBUTES) {
            // Without `WRITE_DAC` the directory can still be judged: if it
            // is already private, nothing needs writing; if not, `set_dacl`
            // fails with an error that names the path.
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                open(FILE_TRAVERSE | READ_CONTROL | FILE_READ_ATTRIBUTES)
            }
            other => other,
        }
    }

    fn kind(&self, object: &File) -> io::Result<ObjectKind> {
        // The handle was opened with `FILE_FLAG_OPEN_REPARSE_POINT`, so
        // these are the attributes of the reparse point itself, if any.
        let attributes = object.metadata()?.file_attributes();
        Ok(if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            ObjectKind::Link
        } else if attributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
            ObjectKind::Directory
        } else {
            ObjectKind::Other
        })
    }

    fn security(&self, object: &File) -> io::Result<SecurityFacts> {
        let mut owner: PSID = std::ptr::null_mut();
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: an open handle with `READ_CONTROL`; the descriptor the
        // owner and DACL point into is freed when `_free` drops, after
        // their last use below.
        let rc = unsafe {
            GetSecurityInfo(
                object.as_raw_handle(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                std::ptr::null_mut(),
                &mut dacl,
                std::ptr::null_mut(),
                &mut descriptor,
            )
        };
        if rc != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(rc as i32));
        }
        let _free = Local(descriptor);
        let mut control = 0u16;
        let mut revision = 0u32;
        // SAFETY: the descriptor returned above.
        if unsafe { GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if owner.is_null() {
            return Err(io::Error::other("the security descriptor has no owner"));
        }
        let owner_sid = sid_string(owner)?;
        let aces = if dacl.is_null() {
            None
        } else {
            // SAFETY: a DACL inside the descriptor above.
            Some(unsafe { read_aces(dacl) }?)
        };
        Ok(SecurityFacts {
            owner_sid,
            dacl_protected: control & SE_DACL_PROTECTED != 0,
            aces,
        })
    }

    fn set_dacl(&self, object: &File, dacl_sddl: &str) -> io::Result<()> {
        let descriptor = Descriptor::from_sddl(dacl_sddl)?;
        // `SetKernelObjectSecurity`, not `SetSecurityInfo`: it sets this
        // directory's DACL and nothing else, while `SetSecurityInfo` would
        // also walk the existing children — possibly hard links planted by
        // whoever could write here — and rewrite their ACLs. The SDDL marks
        // the DACL protected (`P`); `PROTECTED_DACL_SECURITY_INFORMATION`
        // asks for the same.
        // SAFETY: an open handle with `WRITE_DAC` (or the call fails with
        // `ERROR_ACCESS_DENIED`), and a valid self-relative descriptor that
        // lives until `descriptor` is dropped, after the call.
        if unsafe {
            SetKernelObjectSecurity(
                object.as_raw_handle(),
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                descriptor.as_ptr(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

/// Memory `LocalAlloc`ed by the system for the caller, freed on drop.
struct Local(*mut core::ffi::c_void);

impl Drop for Local {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: memory the system allocated for us with `LocalAlloc`.
            unsafe { LocalFree(self.0 as HLOCAL) };
        }
    }
}

/// A self-relative security descriptor built from SDDL, freed on drop.
struct Descriptor(Local);

impl Descriptor {
    fn from_sddl(sddl: &str) -> io::Result<Self> {
        let wide: Vec<u16> = sddl.encode_utf16().chain(std::iter::once(0)).collect();
        let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: a NUL-terminated SDDL string; the descriptor is freed by
        // the `Local` it is wrapped in.
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                std::ptr::null_mut(),
            )
        } == 0
        {
            let e = io::Error::last_os_error();
            return Err(io::Error::new(
                e.kind(),
                format!("building a security descriptor from {sddl}: {e}"),
            ));
        }
        Ok(Self(Local(descriptor)))
    }

    fn as_ptr(&self) -> PSECURITY_DESCRIPTOR {
        self.0.0
    }
}

/// A SID in its string form (`S-1-5-…`).
fn sid_string(sid: PSID) -> io::Result<String> {
    let mut text: *mut u16 = std::ptr::null_mut();
    // SAFETY: a valid SID; the string is freed by `_free`.
    if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let _free = Local(text.cast());
    let mut len = 0usize;
    // SAFETY: a NUL-terminated string from `ConvertSidToStringSidW`.
    while unsafe { *text.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: `len` UTF-16 units precede the NUL.
    let units = unsafe { std::slice::from_raw_parts(text, len) };
    Ok(String::from_utf16_lossy(units))
}

/// The SID of the user this process runs as (`TokenUser`).
pub(super) fn current_user_sid() -> io::Result<String> {
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: the pseudo-handle of this process; the token handle is owned
    // and closed by `token` below.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: an owned handle from `OpenProcessToken`.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let mut size = 0u32;
    // SAFETY: a size query; it fails with `ERROR_INSUFFICIENT_BUFFER` and
    // sets `size`.
    unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            std::ptr::null_mut(),
            0,
            &mut size,
        )
    };
    // u64 elements keep the buffer aligned for `TOKEN_USER`.
    let mut buffer = vec![0u64; (size as usize).div_ceil(8).max(1)];
    // SAFETY: the buffer holds at least `size` bytes, 8-byte aligned.
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buffer.as_mut_ptr().cast(),
            size,
            &mut size,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `GetTokenInformation` filled in a `TOKEN_USER`, whose SID
    // points into the same buffer, which outlives this use.
    let user = unsafe { &*buffer.as_ptr().cast::<TOKEN_USER>() };
    sid_string(user.User.Sid)
}

/// Every ACE of `dacl`.
///
/// # Safety
///
/// `dacl` points to a valid ACL that outlives this call.
unsafe fn read_aces(dacl: *mut ACL) -> io::Result<Vec<AceFacts>> {
    let mut info = ACL_SIZE_INFORMATION::default();
    // SAFETY: a valid ACL (the caller's contract) and an
    // `ACL_SIZE_INFORMATION` of the size passed.
    if unsafe {
        GetAclInformation(
            dacl,
            (&mut info as *mut ACL_SIZE_INFORMATION).cast(),
            std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let mut aces = Vec::with_capacity(info.AceCount as usize);
    for index in 0..info.AceCount {
        let mut ace: *mut core::ffi::c_void = std::ptr::null_mut();
        // SAFETY: `index` is below the ACE count.
        if unsafe { GetAce(dacl, index, &mut ace) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: every ACE starts with an `ACE_HEADER`.
        let header = unsafe { &*ace.cast::<ACE_HEADER>() };
        // A deny entry is laid out like an allow entry, so its trustee is
        // read too: the policy lets deny entries pass, and names them in
        // error messages.
        let (mask, sid) = if header.AceType == ACCESS_ALLOWED || header.AceType == ACCESS_DENIED {
            // SAFETY: an allow or deny ACE, both laid out as
            // `ACCESS_ALLOWED_ACE`, whose SID starts at `SidStart`.
            let allowed = unsafe { &*ace.cast::<ACCESS_ALLOWED_ACE>() };
            let sid = (&allowed.SidStart as *const u32) as PSID;
            (allowed.Mask, sid_string(sid)?)
        } else {
            (0, String::new())
        };
        aces.push(AceFacts {
            ace_type: header.AceType,
            flags: header.AceFlags,
            mask,
            sid,
        });
    }
    Ok(aces)
}
