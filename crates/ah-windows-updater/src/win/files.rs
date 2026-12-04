// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The private directory and the files held in it
//! (bpp-windows-updater-question.md §3.8).
//!
//! - The directory is created with its protected ACL in one call (never
//!   created and then restricted), refused when it already exists, and its
//!   owner and DACL are read back and checked.
//! - Reparse points are never followed: the parents are checked, and every
//!   handle is opened with `FILE_FLAG_OPEN_REPARSE_POINT` and checked.
//! - A downloaded file is written, closed, and reopened read-only with
//!   `FILE_SHARE_READ` only, so no process can write, rename or delete it
//!   while it is held; its SHA-256 is computed through that handle, and
//!   `WinVerifyTrust` gets the same handle.

use super::util::{last_error, wide, win32_error};
use crate::acl::{AceFacts, private_dir_sddl, verify_private_acl};
use crate::paths::is_private_dir_name;
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use windows_sys::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, ERROR_SUCCESS, GENERIC_READ, GetLastError, HANDLE, HLOCAL, LocalFree,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
    SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
    DACL_SECURITY_INFORMATION, GetAce, GetAclInformation, GetSecurityDescriptorControl,
    GetTokenInformation, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SE_DACL_PROTECTED,
    SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    CopyFileW, CreateDirectoryW, DeleteFileW, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, GetDiskFreeSpaceExW, GetFileAttributesW, INVALID_FILE_ATTRIBUTES,
    RemoveDirectoryW,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// Frees a `LocalAlloc`ed pointer when dropped.
struct Local(*mut core::ffi::c_void);

impl Drop for Local {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: memory the system allocated for us with LocalAlloc.
            unsafe { LocalFree(self.0 as HLOCAL) };
        }
    }
}

fn sid_string(sid: PSID) -> Result<String, String> {
    let mut s: *mut u16 = std::ptr::null_mut();
    // SAFETY: a valid SID; the string is freed below.
    if unsafe { ConvertSidToStringSidW(sid, &mut s) } == 0 {
        return Err(last_error("a SID cannot be read"));
    }
    let _free = Local(s.cast());
    // SAFETY: a NUL-terminated string from ConvertSidToStringSidW.
    Ok(unsafe { super::util::from_wide_ptr(s) })
}

/// The current user's SID, as text.
pub fn current_user_sid() -> Result<String, String> {
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: the pseudo-handle of this process.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(last_error("the user's token cannot be opened"));
    }
    // SAFETY: an owned handle from OpenProcessToken.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let mut size = 0u32;
    // SAFETY: a size query.
    unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            std::ptr::null_mut(),
            0,
            &mut size,
        )
    };
    let mut buf = vec![0u64; (size as usize).div_ceil(8).max(1)];
    // SAFETY: the buffer holds `size` bytes, u64-aligned.
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buf.as_mut_ptr().cast(),
            size,
            &mut size,
        )
    } == 0
    {
        return Err(last_error("the user's SID cannot be read"));
    }
    // SAFETY: GetTokenInformation filled a TOKEN_USER.
    let user = unsafe { &*buf.as_ptr().cast::<TOKEN_USER>() };
    sid_string(user.User.Sid)
}

/// 128 random bits, as 32 lower-case hex digits.
pub fn random_name() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    // SAFETY: the buffer holds 16 bytes.
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            bytes.as_mut_ptr(),
            bytes.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status < 0 {
        return Err(format!(
            "no random name could be generated (NTSTATUS {status:#x})"
        ));
    }
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn attributes(path: &str) -> Option<u32> {
    let p = wide(path);
    // SAFETY: a valid path string.
    let a = unsafe { GetFileAttributesW(p.as_ptr()) };
    (a != INVALID_FILE_ATTRIBUTES).then_some(a)
}

/// Creates `path` with the inherited ACL if it does not exist, and refuses
/// it when it is (or has become) a reparse point.
fn ensure_plain_dir(path: &str) -> Result<(), String> {
    if attributes(path).is_none() {
        let p = wide(path);
        // SAFETY: a valid path; the parent's ACL is inherited.
        if unsafe { CreateDirectoryW(p.as_ptr(), std::ptr::null()) } == 0 {
            // SAFETY: no preconditions.
            let code = unsafe { GetLastError() };
            if code != ERROR_ALREADY_EXISTS {
                return Err(win32_error(&format!("{path} cannot be created"), code));
            }
        }
    }
    match attributes(path) {
        Some(a) if a & FILE_ATTRIBUTE_REPARSE_POINT != 0 => Err(format!(
            "{path} is a link or junction; the helper does not follow it"
        )),
        Some(_) => Ok(()),
        None => Err(last_error(&format!("{path} cannot be read"))),
    }
}

/// Creates the parents of the private directories
/// (`%LOCALAPPDATA%\Agent Harbor\updates` and `...\update-logs`) when
/// missing, refusing links.
pub fn ensure_parent_dirs(local_app_data: &str, leaf: &str) -> Result<(), String> {
    let base = format!(
        "{}\\{}",
        local_app_data.trim_end_matches('\\'),
        crate::constants::LOCAL_APP_DATA_DIR
    );
    ensure_plain_dir(&base)?;
    ensure_plain_dir(leaf)
}

/// Opens a directory without following a reparse point, for reading its
/// security.
fn open_dir_no_follow(path: &str) -> Result<File, String> {
    OpenOptions::new()
        .access_mode(GENERIC_READ)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|e| format!("{path} cannot be opened: {e}"))
}

/// Reads the owner and DACL of an open directory and checks them.
fn verify_dir_security(dir: &File, user_sid: &str) -> Result<(), String> {
    let mut owner: PSID = std::ptr::null_mut();
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: an open handle; the descriptor is freed below.
    let rc = unsafe {
        GetSecurityInfo(
            dir.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut sd,
        )
    };
    if rc != ERROR_SUCCESS {
        return Err(win32_error("its security cannot be read", rc));
    }
    let _free = Local(sd);
    let mut control = 0u16;
    let mut revision = 0u32;
    // SAFETY: the descriptor returned above.
    if unsafe { GetSecurityDescriptorControl(sd, &mut control, &mut revision) } == 0 {
        return Err(last_error("its security cannot be read"));
    }
    let owner_sid = sid_string(owner)?;
    let mut aces = Vec::new();
    if !dacl.is_null() {
        let mut info = ACL_SIZE_INFORMATION::default();
        // SAFETY: a DACL inside the descriptor above.
        if unsafe {
            GetAclInformation(
                dacl,
                (&mut info as *mut ACL_SIZE_INFORMATION).cast(),
                std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
                AclSizeInformation,
            )
        } == 0
        {
            return Err(last_error("its ACL cannot be read"));
        }
        for i in 0..info.AceCount {
            let mut ace: *mut core::ffi::c_void = std::ptr::null_mut();
            // SAFETY: `i` is below the ACE count.
            if unsafe { GetAce(dacl, i, &mut ace) } == 0 {
                return Err(last_error("its ACL cannot be read"));
            }
            // SAFETY: every ACE starts with an ACE_HEADER.
            let header = unsafe { &*ace.cast::<ACE_HEADER>() };
            let (mask, sid) = if header.AceType == crate::acl::ACCESS_ALLOWED {
                // SAFETY: an ACCESS_ALLOWED_ACE, whose SID starts at SidStart.
                let allowed = unsafe { &*ace.cast::<ACCESS_ALLOWED_ACE>() };
                let sid_ptr = (&allowed.SidStart as *const u32) as PSID;
                (allowed.Mask, sid_string(sid_ptr)?)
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
    }
    verify_private_acl(
        &owner_sid,
        user_sid,
        control & SE_DACL_PROTECTED != 0,
        &aces,
    )
}

/// Creates `<updates root>\<128-bit random>` with the private ACL, refusing
/// an existing directory, and checks what Windows recorded.
pub fn create_private_dir(updates_root: &str) -> Result<String, String> {
    let user = current_user_sid()?;
    let name = random_name()?;
    debug_assert!(is_private_dir_name(&name));
    let path = format!("{}\\{name}", updates_root.trim_end_matches('\\'));
    let sddl = wide(&private_dir_sddl(&user)?);
    let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: a valid SDDL string; the descriptor is freed below.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(last_error("the private directory's ACL cannot be built"));
    }
    let _free = Local(sd);
    let attrs = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd,
        bInheritHandle: 0,
    };
    let p = wide(&path);
    // SAFETY: a valid path and security attributes.
    if unsafe { CreateDirectoryW(p.as_ptr(), &attrs) } == 0 {
        // SAFETY: no preconditions.
        let code = unsafe { GetLastError() };
        if code == ERROR_ALREADY_EXISTS {
            return Err(format!(
                "{path} already exists; the helper does not reuse a directory"
            ));
        }
        return Err(win32_error(&format!("{path} cannot be created"), code));
    }
    let dir = open_dir_no_follow(&path)?;
    let meta = dir.metadata().map_err(|e| format!("{path} cannot be read: {e}"))?;
    let checked = if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        Err("is a link or junction".to_string())
    } else {
        verify_dir_security(&dir, &user)
    };
    drop(dir);
    if let Err(e) = checked {
        remove_dir(&path);
        return Err(format!(
            "The private directory {path} {e}. Nothing was installed."
        ));
    }
    Ok(path)
}

/// Removes an empty directory, ignoring failure.
pub fn remove_dir(path: &str) {
    let p = wide(path);
    // SAFETY: a valid path.
    unsafe { RemoveDirectoryW(p.as_ptr()) };
}

/// Deletes a file, ignoring failure (it may already be gone).
pub fn delete_file(path: &str) {
    let p = wide(path);
    // SAFETY: a valid path.
    unsafe { DeleteFileW(p.as_ptr()) };
}

/// Copies a file to a new name, failing if the target exists.
pub fn copy_new(from: &str, to: &str) -> Result<(), String> {
    let (f, t) = (wide(from), wide(to));
    // SAFETY: valid paths; bFailIfExists = TRUE.
    if unsafe { CopyFileW(f.as_ptr(), t.as_ptr(), 1) } == 0 {
        return Err(last_error(&format!("{from} cannot be copied to {to}")));
    }
    Ok(())
}

/// Creates a new file for writing; nobody else may open it meanwhile.
pub fn create_new_file(path: &str) -> Result<File, String> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .open(path)
        .map_err(|e| format!("{path} cannot be created: {e}"))
}

/// A file held open for reading only, sharing nothing but reading, until
/// dropped.
pub struct HeldFile {
    pub file: File,
    pub path: String,
}

impl HeldFile {
    /// Opens `path` read-only with `FILE_SHARE_READ` only, not following a
    /// reparse point, and refuses anything but a regular file.
    pub fn open(path: &str) -> Result<HeldFile, String> {
        let file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
            .map_err(|e| format!("{path} cannot be opened: {e}"))?;
        let meta = file.metadata().map_err(|e| format!("{path} cannot be read: {e}"))?;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 || !meta.is_file() {
            return Err(format!("{path} is not a regular file"));
        }
        Ok(HeldFile {
            file,
            path: path.to_string(),
        })
    }

    /// The raw handle, for WinVerifyTrust.
    pub fn handle(&self) -> HANDLE {
        self.file.as_raw_handle()
    }

    /// The SHA-256 of the file's bytes, read through the held handle; the
    /// position is reset afterwards.
    pub fn sha256_hex(&mut self) -> Result<String, String> {
        self.file
            .seek(SeekFrom::Start(0))
            .map_err(|e| format!("{} cannot be read: {e}", self.path))?;
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 1 << 16];
        loop {
            let n = self
                .file
                .read(&mut buf)
                .map_err(|e| format!("{} cannot be read: {e}", self.path))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        self.file
            .seek(SeekFrom::Start(0))
            .map_err(|e| format!("{} cannot be read: {e}", self.path))?;
        Ok(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
    }
}

/// The bytes free to this user on the drive that holds `dir`.
pub fn free_bytes(dir: &str) -> Result<u64, String> {
    let p = wide(dir);
    let mut free = 0u64;
    // SAFETY: a valid path and out pointer.
    if unsafe {
        GetDiskFreeSpaceExW(
            p.as_ptr(),
            &mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(last_error(&format!(
            "the free space on the drive of {dir} cannot be read"
        )));
    }
    Ok(free)
}
