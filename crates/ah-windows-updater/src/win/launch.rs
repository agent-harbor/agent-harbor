// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Starting `msiexec` and the app, both with the helper's own (unelevated)
//! token through `CreateProcessW`: the helper never asks for elevation
//! itself. Windows Installer asks for it when a per-machine package needs
//! it (bpp-windows-updater-question.md §3.7, §3.8).
//! <https://learn.microsoft.com/windows/win32/api/processthreadsapi/nf-processthreadsapi-createprocessw>

use super::util::{last_error, system_dir, wide};
use crate::constants::GUI_EXE_NAME;
use crate::msiexec::msiexec_command_line;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use windows_sys::Win32::System::Threading::{
    CreateProcessW, GetExitCodeProcess, INFINITE, PROCESS_INFORMATION, STARTUPINFOW,
    WaitForSingleObject,
};

/// Starts `application` with `command_line` in `cwd`, inheriting no
/// handles. Returns the process handle.
fn start(application: &str, command_line: &str, cwd: Option<&str>) -> Result<OwnedHandle, String> {
    let app = wide(application);
    // CreateProcessW may write into the command line buffer.
    let mut cmd = wide(command_line);
    let dir = cwd.map(wide);
    let si = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();
    // SAFETY: valid strings and structures; no handles are inherited.
    let ok = unsafe {
        CreateProcessW(
            app.as_ptr(),
            cmd.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            0,
            std::ptr::null(),
            dir.as_ref().map_or(std::ptr::null(), |d| d.as_ptr()),
            &si,
            &mut pi,
        )
    };
    if ok == 0 {
        return Err(last_error(&format!("{application} cannot be started")));
    }
    // SAFETY: handles CreateProcessW returned to us.
    let process = unsafe { OwnedHandle::from_raw_handle(pi.hProcess) };
    // SAFETY: as above; the thread handle is not needed.
    drop(unsafe { OwnedHandle::from_raw_handle(pi.hThread) });
    Ok(process)
}

/// Runs `%SystemRoot%\System32\msiexec.exe <arguments>` and waits for it.
/// Returns its exit code.
pub fn run_msiexec(arguments: &str) -> Result<u32, String> {
    let msiexec = format!("{}\\msiexec.exe", system_dir()?);
    let command_line = msiexec_command_line(&msiexec, arguments)?;
    let process = start(&msiexec, &command_line, None)?;
    // SAFETY: an open process handle.
    unsafe { WaitForSingleObject(process.as_raw_handle(), INFINITE) };
    let mut code = 0u32;
    // SAFETY: an exited process.
    if unsafe { GetExitCodeProcess(process.as_raw_handle(), &mut code) } == 0 {
        return Err(last_error("msiexec's exit code cannot be read"));
    }
    Ok(code)
}

/// Starts `<install dir>\Agent Harbor.exe` without waiting for it.
pub fn relaunch_gui(install_dir: &str) -> Result<(), String> {
    let dir = install_dir.trim_end_matches('\\');
    let exe = format!("{dir}\\{GUI_EXE_NAME}");
    start(&exe, &format!("\"{exe}\""), Some(dir)).map(drop)
}
