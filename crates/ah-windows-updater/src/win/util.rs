// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! UTF-16 strings, errors and the few well-known locations.

use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use windows_sys::Win32::Foundation::{GetLastError, MAX_PATH};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows_sys::Win32::UI::Shell::{FOLDERID_LocalAppData, SHGetKnownFolderPath};

/// A NUL-terminated UTF-16 copy of `s`.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// A NUL-terminated UTF-16 copy of a path.
pub fn wide_path(p: &Path) -> Vec<u16> {
    p.as_os_str().encode_wide().chain(Some(0)).collect()
}

/// The text of a UTF-16 buffer, up to its first NUL.
pub fn from_wide(buf: &[u16]) -> String {
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..n])
}

/// The text of a NUL-terminated UTF-16 string.
///
/// # Safety
/// `p` must be null or point to a NUL-terminated UTF-16 string.
pub unsafe fn from_wide_ptr(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut n = 0usize;
    // SAFETY: the caller guarantees a terminating NUL.
    while unsafe { *p.add(n) } != 0 {
        n += 1;
    }
    // SAFETY: `n` units were just read.
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, n) })
}

/// `<what>: <the last Win32 error's text>`.
pub fn last_error(what: &str) -> String {
    // SAFETY: no preconditions.
    let code = unsafe { GetLastError() };
    win32_error(what, code)
}

/// `<what>: <the text of a Win32 error code>`.
pub fn win32_error(what: &str, code: u32) -> String {
    format!("{what}: {}", std::io::Error::from_raw_os_error(code as i32))
}

/// The helper's own image path.
pub fn own_exe() -> Result<String, String> {
    std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .map_err(|e| format!("the helper's own path cannot be read: {e}"))
}

/// `%LOCALAPPDATA%`, from the shell's known folder (not the environment,
/// which the caller controls).
pub fn local_app_data() -> Result<String, String> {
    let mut p: *mut u16 = std::ptr::null_mut();
    // SAFETY: valid GUID pointer and out pointer; the result is freed below.
    let hr =
        unsafe { SHGetKnownFolderPath(&FOLDERID_LocalAppData, 0, std::ptr::null_mut(), &mut p) };
    // SAFETY: on success `p` is a NUL-terminated string; on failure null.
    let s = unsafe { from_wide_ptr(p) };
    // SAFETY: CoTaskMemFree accepts null and the shell's allocation.
    unsafe { CoTaskMemFree(p as *const _) };
    if hr < 0 || s.is_empty() {
        return Err(format!("%LOCALAPPDATA% cannot be found (HRESULT {hr:#x})"));
    }
    Ok(s)
}

/// `%SystemRoot%\System32`, from the system (not the environment).
pub fn system_dir() -> Result<String, String> {
    let mut buf = vec![0u16; MAX_PATH as usize + 1];
    // SAFETY: the buffer holds `buf.len()` units.
    let n = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) };
    if n == 0 || n as usize >= buf.len() {
        return Err(last_error("the system directory cannot be read"));
    }
    Ok(from_wide(&buf[..n as usize]))
}
