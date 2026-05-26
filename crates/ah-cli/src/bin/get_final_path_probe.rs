// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `get_final_path_probe` — a tiny Win32 helper that exists ONLY to be
//! launched from inside an `ah agent sandbox --fs-snapshots
//! agentfs-interpose` test process so the integration test
//! `e2e_windows_sandbox_interpose_get_final_path_returns_original` in
//! `crates/ah-cli/tests/sandbox_workspace_agentfs_windows.rs` can pin
//! the M3.6 `GetFinalPathNameByHandleW` rewrite end-to-end.
//!
//! Behavior:
//!   `get_final_path_probe.exe <workspace_relative_path>`
//!   1. `CreateFileW(path)` — under the shim this routes through the
//!      daemon and gets a daemon-proxied HANDLE registered in the
//!      shim's HANDLE map.
//!   2. `GetFinalPathNameByHandleW(handle, FILE_NAME_NORMALIZED |
//!      VOLUME_NAME_DOS)` — the shim's rewrite hook intercepts this
//!      and MUST return the original workspace-side path (the
//!      argument that was passed to step 1), NOT the daemon's
//!      backing-store path.
//!   3. Prints two lines to stdout:
//!        `OPENED=<absolute path that was passed to CreateFileW>`
//!        `RESOLVED=<path returned by GetFinalPathNameByHandleW>`
//!   4. Returns 0 on success; non-zero on any Win32 failure.
//!
//! The test parses those two lines and asserts the RESOLVED path
//! refers to the same workspace-side location as the OPENED path
//! (after stripping any `\\?\` extended-length prefix).  Without the
//! shim's rewrite, RESOLVED would be the daemon's backing-store
//! path (e.g. `C:\Users\…\AgentFS\branch\upper\…`), bypassing the
//! shim entirely on re-open — that's the exact bypass the M3.6
//! rewrite closes.
//!
//! Why a separate binary?
//! ----------------------
//! The integration test process itself is NOT under the shim — the
//! shim is only injected into the sandboxed child by
//! `ah agent sandbox`. To exercise the rewrite end-to-end we need
//! a process that the sandbox CAN inject into; bash / PowerShell do
//! not call `GetFinalPathNameByHandleW` from their builtins in a
//! way we can reliably observe, so we ship a purpose-built helper.

#![cfg(target_os = "windows")]

use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;

use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, GetFinalPathNameByHandleW, FILE_ATTRIBUTE_NORMAL, FILE_NAME_NORMALIZED,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, VOLUME_NAME_DOS,
};

fn to_wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 2 {
        eprintln!("usage: get_final_path_probe <workspace_relative_path>");
        return std::process::ExitCode::from(2);
    }
    let rel_path = &args[1];

    // Resolve to an absolute path FROM THE CURRENT DIRECTORY — when launched
    // by the sandbox we inherit the workspace as cwd. We MUST pass an
    // absolute path to CreateFileW (the shim's path canonicalization only
    // routes paths that resolve under the workspace root).
    let cwd = match std::env::current_dir() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("current_dir failed: {e}");
            return std::process::ExitCode::from(3);
        }
    };
    let absolute: PathBuf = if std::path::Path::new(rel_path).is_absolute() {
        PathBuf::from(rel_path)
    } else {
        cwd.join(rel_path)
    };
    let absolute_str = absolute.to_string_lossy().to_string();

    // 1) CreateFileW(absolute_path) — the shim should intercept and
    //    return a daemon-proxied HANDLE.
    let wide = to_wide(&absolute_str);
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            0, // DesiredAccess = 0 → metadata-only open
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        let err = unsafe { GetLastError() };
        eprintln!("CreateFileW({absolute_str:?}) failed: GLE={err}");
        return std::process::ExitCode::from(4);
    }

    // 2) GetFinalPathNameByHandleW(handle, FILE_NAME_NORMALIZED |
    //    VOLUME_NAME_DOS) — the shim's hook should rewrite the answer
    //    to the original interpose-side path.
    //
    // Two-phase call: first with NULL buffer to learn the required
    // size; then with a heap buffer.  This also pins the shim's
    // "buffer too small → return required-size-INCLUDING-NUL"
    // behavior.
    let needed = unsafe {
        GetFinalPathNameByHandleW(
            handle,
            std::ptr::null_mut(),
            0,
            FILE_NAME_NORMALIZED | VOLUME_NAME_DOS,
        )
    };
    if needed == 0 {
        let err = unsafe { GetLastError() };
        eprintln!("GetFinalPathNameByHandleW(probe-size) failed: GLE={err}");
        unsafe { CloseHandle(handle) };
        return std::process::ExitCode::from(5);
    }
    let mut buf: Vec<u16> = vec![0u16; needed as usize];
    let written = unsafe {
        GetFinalPathNameByHandleW(
            handle,
            buf.as_mut_ptr(),
            buf.len() as u32,
            FILE_NAME_NORMALIZED | VOLUME_NAME_DOS,
        )
    };
    if written == 0 || (written as usize) > buf.len() {
        let err = unsafe { GetLastError() };
        eprintln!(
            "GetFinalPathNameByHandleW(real) failed: written={written} buf_len={} GLE={err}",
            buf.len()
        );
        unsafe { CloseHandle(handle) };
        return std::process::ExitCode::from(6);
    }
    let resolved = std::ffi::OsString::from_wide(&buf[..written as usize]);
    let resolved_str = resolved.to_string_lossy().to_string();

    unsafe { CloseHandle(handle) };

    // Emit on a SINGLE PRINTLN per line so the test's line-based
    // parser doesn't have to handle interleaving.
    println!("OPENED={absolute_str}");
    println!("RESOLVED={resolved_str}");
    std::process::ExitCode::SUCCESS
}
