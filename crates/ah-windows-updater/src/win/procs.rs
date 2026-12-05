// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The processes that run from a directory, found by image path: a
//! ToolHelp snapshot, then `QueryFullProcessImageNameW` through a
//! `PROCESS_QUERY_LIMITED_INFORMATION` handle (which every process but a
//! few protected system ones grants to an administrator or LocalSystem, and
//! the user's own processes grant to the user).
//!
//! Detection only. Nothing in this crate stops, closes or kills a process
//! (specs/Packaging.md, "Windows Updates": "Applying an update never
//! force-closes anything"; the package guard "kill[s] nothing").
//! <https://learn.microsoft.com/windows/win32/api/tlhelp32/nf-tlhelp32-createtoolhelp32snapshot>

use super::util::{from_wide, last_error};
use crate::paths::is_under;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW, WaitForSingleObject,
};

/// A process found running from a watched directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningProcess {
    pub pid: u32,
    /// The full image path (or, from Restart Manager, the application name).
    pub image: String,
}

/// The full image path of a process, when it can be queried.
pub fn image_path(pid: u32) -> Option<String> {
    // SAFETY: plain call; a null result is handled.
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if h.is_null() {
        return None;
    }
    // SAFETY: an owned process handle.
    let h = unsafe { OwnedHandle::from_raw_handle(h) };
    let mut buf = vec![0u16; 32_768];
    let mut len = buf.len() as u32;
    // SAFETY: the buffer holds `len` units.
    let ok = unsafe {
        QueryFullProcessImageNameW(
            h.as_raw_handle(),
            PROCESS_NAME_WIN32,
            buf.as_mut_ptr(),
            &mut len,
        )
    };
    (ok != 0).then(|| from_wide(&buf[..len as usize]))
}

/// Every process (other than this one) whose image lies under one of
/// `dirs`. A process whose image cannot be queried is not listed.
pub fn processes_under(dirs: &[String]) -> Result<Vec<RunningProcess>, String> {
    // SAFETY: a snapshot of all processes.
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap == INVALID_HANDLE_VALUE || snap.is_null() {
        return Err(last_error("the process list cannot be read"));
    }
    // SAFETY: an owned snapshot handle.
    let snap = unsafe { OwnedHandle::from_raw_handle(snap) };
    // SAFETY: no preconditions.
    let own = unsafe { GetCurrentProcessId() };
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut found = Vec::new();
    // SAFETY: an open snapshot and a sized entry.
    let mut ok = unsafe { Process32FirstW(snap.as_raw_handle(), &mut entry) };
    while ok != 0 {
        let pid = entry.th32ProcessID;
        if pid != 0 && pid != 4 && pid != own {
            if let Some(image) = image_path(pid) {
                if dirs.iter().any(|d| is_under(&image, d)) {
                    found.push(RunningProcess { pid, image });
                }
            }
        }
        // SAFETY: as above.
        ok = unsafe { Process32NextW(snap.as_raw_handle(), &mut entry) };
    }
    Ok(found)
}

/// Waits until the process `pid` has exited, or `deadline` passes. A
/// process that cannot be opened (already gone) counts as exited. Returns
/// whether it exited.
pub fn wait_for_exit(pid: u32, deadline: Instant) -> bool {
    // SAFETY: plain call; a null result is handled.
    let h = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    if h.is_null() {
        return true;
    }
    // SAFETY: an owned process handle.
    let h = unsafe { OwnedHandle::from_raw_handle(h) };
    let left = deadline.saturating_duration_since(Instant::now());
    let ms = u32::try_from(left.as_millis()).unwrap_or(u32::MAX - 1);
    // SAFETY: an open handle with SYNCHRONIZE access.
    unsafe { WaitForSingleObject(h.as_raw_handle(), ms) == WAIT_OBJECT_0 }
}

/// Sleeps for a short poll interval.
pub fn pause() {
    std::thread::sleep(Duration::from_millis(500));
}
