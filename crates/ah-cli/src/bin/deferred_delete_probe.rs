// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Windows-only test-helper binary (see the `[[bin]]` block in
// `crates/ah-cli/Cargo.toml`). Its stdout writes are the wire signal the
// integration test asserts on. Runs inside a sandboxed child with no
// tracing subscriber — same category as the DLL-injection shim binaries.
// Opt out of the workspace-level ban on `println!` at the file level
// rather than lifting it for all of ah-cli.
#![allow(clippy::disallowed_methods)]

//! `deferred_delete_probe` — a Win32 helper that exercises strict
//! NT delete-on-close semantics across a `DuplicateHandle`d HANDLE.
//!
//! The probe is launched from inside an `ah agent sandbox
//! --fs-snapshots agentharborfs-interpose` child by the integration test
//! `e2e_windows_sandbox_interpose_deferred_delete_on_close`, so the
//! shim's hooks (CreateFileW, DuplicateHandle, SetFileInformationByHandle,
//! CloseHandle, NtClose) are all active for the helper's calls.
//!
//! Process flow:
//!
//!   1. `CreateFileW(path)` → daemon-proxied HANDLE A.
//!   2. `DuplicateHandle(A)` → HANDLE B (same fd_id, refcount = 2).
//!   3. `SetFileInformationByHandle(A, FileDispositionInfo{DeleteFile=1})`
//!      → flips pending_delete on the shared FdState; does NOT yet
//!      issue Request::Unlink (deferred per M3.9).
//!   4. Read 1 byte from B — file is still open and visible.
//!   5. `CloseHandle(A)` → refcount drops to 1; was_last=false so
//!      no Unlink yet.
//!   6. Read 1 byte from B again — must still succeed.
//!   7. `CloseHandle(B)` → refcount drops to 0; was_last=true and
//!      pending_delete=true → shim closes the kernel HANDLE, then
//!      issues Request::Unlink for the overlay metadata.
//!   8. Probe exits 0.
//!
//! The integration test launches the probe, then (after the sandbox
//! exits) asserts that the sandbox overlay observed the target as
//! deleted while the host lower-layer file remains intact.
//!
//! Per-step diagnostic lines (stdout):
//!   `OPENED=<path>`
//!   `DUP_OK`
//!   `MARKED_DELETE_OK`
//!   `READ_B_BEFORE_CLOSE_A=<n_bytes>`
//!   `CLOSED_A`
//!   `READ_B_AFTER_CLOSE_A=<n_bytes>`
//!   `CLOSED_B`
//!   `STAT_AFTER_CLOSE_NOT_FOUND`
//!   `DONE`

#[cfg(target_os = "windows")]
use std::io::Write;
#[cfg(target_os = "windows")]
use std::os::windows::ffi::OsStrExt;
#[cfg(target_os = "windows")]
use std::path::PathBuf;

#[cfg(target_os = "windows")]
use windows_sys::Win32::Foundation::{
    CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, GetLastError, INVALID_HANDLE_VALUE,
    SetLastError,
};
#[cfg(target_os = "windows")]
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, GetFileAttributesW, OPEN_EXISTING, ReadFile, SetFileInformationByHandle,
};
#[cfg(target_os = "windows")]
use windows_sys::Win32::System::Threading::GetCurrentProcess;

#[cfg(not(target_os = "windows"))]
fn main() -> std::process::ExitCode {
    std::process::ExitCode::from(1)
}

#[cfg(target_os = "windows")]
fn to_wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

#[cfg(target_os = "windows")]
fn write_stdout_line(line: &str) -> std::io::Result<()> {
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(line.as_bytes())?;
    stdout.write_all(b"\n")
}

/// `FILE_INFO_BY_HANDLE_CLASS::FileDispositionInfo` == 4.
#[cfg(target_os = "windows")]
const FILE_DISPOSITION_INFO: i32 = 4;
#[cfg(target_os = "windows")]
const DELETE_ACCESS: u32 = 0x0001_0000;
#[cfg(target_os = "windows")]
const INVALID_FILE_ATTRIBUTES: u32 = u32::MAX;
#[cfg(target_os = "windows")]
const ERROR_FILE_NOT_FOUND: u32 = 2;
#[cfg(target_os = "windows")]
const ERROR_PATH_NOT_FOUND: u32 = 3;

#[cfg(target_os = "windows")]
#[repr(C)]
struct FileDispositionInfoStruct {
    delete_file: u8,
}

#[cfg(target_os = "windows")]
fn read_one_byte(handle: windows_sys::Win32::Foundation::HANDLE) -> std::io::Result<usize> {
    let mut buf = [0u8; 1];
    let mut read = 0u32;
    unsafe { SetLastError(0) };
    let ok = unsafe {
        ReadFile(
            handle,
            buf.as_mut_ptr() as *mut _,
            buf.len() as u32,
            &mut read,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        let err = unsafe { GetLastError() };
        return Err(std::io::Error::from_raw_os_error(err as i32));
    }
    Ok(read as usize)
}

#[cfg(target_os = "windows")]
fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 2 {
        tracing::error!("usage: deferred_delete_probe <workspace_relative_path>");
        return std::process::ExitCode::from(2);
    }
    let rel_path = &args[1];

    let cwd = match std::env::current_dir() {
        Ok(p) => p,
        Err(e) => {
            tracing::error!("current_dir failed: {e}");
            return std::process::ExitCode::from(3);
        }
    };
    let absolute: PathBuf = if std::path::Path::new(rel_path).is_absolute() {
        PathBuf::from(rel_path)
    } else {
        cwd.join(rel_path)
    };
    let absolute_str = absolute.to_string_lossy().to_string();
    let wide = to_wide(&absolute_str);

    // Step 1: open the file for read.  Share DELETE so the
    // disposition-info delete-on-close can flow through without
    // ERROR_SHARING_VIOLATION.
    let handle_a = unsafe {
        CreateFileW(
            wide.as_ptr(),
            FILE_GENERIC_READ | DELETE_ACCESS,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        )
    };
    if handle_a == INVALID_HANDLE_VALUE {
        tracing::error!("CreateFileW failed: GLE={}", unsafe { GetLastError() });
        return std::process::ExitCode::from(4);
    }
    println!("OPENED={absolute_str}");

    // Step 2: DuplicateHandle.
    let mut handle_b: windows_sys::Win32::Foundation::HANDLE = std::ptr::null_mut();
    let cur = unsafe { GetCurrentProcess() };
    let dup_ok = unsafe {
        DuplicateHandle(
            cur,
            handle_a,
            cur,
            &mut handle_b,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        )
    };
    if dup_ok == 0 || handle_b.is_null() {
        tracing::error!("DuplicateHandle failed: GLE={}", unsafe { GetLastError() });
        unsafe { CloseHandle(handle_a) };
        return std::process::ExitCode::from(5);
    }
    println!("DUP_OK");

    // Step 3: mark delete-on-close via HANDLE A.
    let info = FileDispositionInfoStruct { delete_file: 1 };
    let mark_ok = unsafe {
        SetFileInformationByHandle(
            handle_a,
            FILE_DISPOSITION_INFO,
            &info as *const _ as *const _,
            std::mem::size_of::<FileDispositionInfoStruct>() as u32,
        )
    };
    if mark_ok == 0 {
        tracing::error!(
            "SetFileInformationByHandle(FileDispositionInfo) failed: GLE={}",
            unsafe { GetLastError() }
        );
        unsafe {
            CloseHandle(handle_b);
            CloseHandle(handle_a);
        }
        return std::process::ExitCode::from(6);
    }
    println!("MARKED_DELETE_OK");

    // Step 4: read 1 byte via the dup'd HANDLE B BEFORE closing A.
    match read_one_byte(handle_b) {
        Ok(n) => println!("READ_B_BEFORE_CLOSE_A={n}"),
        Err(e) => {
            tracing::error!("ReadFile(B) before close A failed: {e}");
            unsafe {
                CloseHandle(handle_b);
                CloseHandle(handle_a);
            }
            return std::process::ExitCode::from(7);
        }
    }

    // Step 5: close HANDLE A.  refcount drops to 1; was_last=false
    // so the shim must NOT issue Request::Unlink yet.
    let close_a_ok = unsafe { CloseHandle(handle_a) };
    if close_a_ok == 0 {
        tracing::error!("CloseHandle(A) failed: GLE={}", unsafe { GetLastError() });
        unsafe { CloseHandle(handle_b) };
        return std::process::ExitCode::from(8);
    }
    println!("CLOSED_A");

    // Step 6: read 1 byte via B AFTER closing A.  This is the
    // critical NT semantics check: with eager unlink (the pre-M3.9
    // behaviour) the daemon-side state would already reflect the
    // delete, and depending on the overlay's semantics the read
    // could fail or return stale bytes.  With deferred semantics
    // the read MUST still succeed (the file isn't actually deleted
    // until B closes too).
    //
    // Note: the kernel's delete-on-close was set on the
    // backing-store HANDLE via call_next!(SetFileInformationByHandle),
    // so the read goes against the still-open backing-store FCB —
    // the kernel allows reads on a file pending-delete while a
    // HANDLE is open.
    match read_one_byte(handle_b) {
        Ok(n) => println!("READ_B_AFTER_CLOSE_A={n}"),
        Err(e) => {
            tracing::error!("ReadFile(B) after close A failed: {e}");
            unsafe { CloseHandle(handle_b) };
            return std::process::ExitCode::from(9);
        }
    }

    // Step 7: close HANDLE B.  Now refcount=0 and pending_delete=true
    // → the shim lets the kernel close complete, then issues
    // Request::Unlink for overlay metadata.
    let close_b_ok = unsafe { CloseHandle(handle_b) };
    if close_b_ok == 0 {
        tracing::error!("CloseHandle(B) failed: GLE={}", unsafe { GetLastError() });
        return std::process::ExitCode::from(10);
    }
    println!("CLOSED_B");
    unsafe { SetLastError(0) };
    let attrs = unsafe { GetFileAttributesW(wide.as_ptr()) };
    if attrs != INVALID_FILE_ATTRIBUTES {
        tracing::error!(
            "GetFileAttributesW after last close unexpectedly found attributes={attrs:#x}"
        );
        return std::process::ExitCode::from(11);
    }
    let stat_err = unsafe { GetLastError() };
    if stat_err != ERROR_FILE_NOT_FOUND && stat_err != ERROR_PATH_NOT_FOUND {
        tracing::error!(
            "GetFileAttributesW after last close failed with unexpected GLE={stat_err}"
        );
        return std::process::ExitCode::from(12);
    }
    if let Err(e) = write_stdout_line("STAT_AFTER_CLOSE_NOT_FOUND") {
        tracing::error!("stdout write failed: {e}");
        return std::process::ExitCode::from(13);
    }
    println!("DONE");
    std::process::ExitCode::SUCCESS
}
