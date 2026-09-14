// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// This is a Windows-only test-helper binary (see the `[[bin]]` block in
// `crates/ah-cli/Cargo.toml`). Its stdout writes (`ENTRY=<name>`, `DONE`)
// are the wire signal the integration test asserts on. Runs inside a
// sandboxed child with no tracing subscriber — same category as the
// DLL-injection shim binaries. Opt out of the workspace-level ban on
// `println!` at the file level rather than lifting it for all of ah-cli.
// `NTSTATUS` mirrors the Win32 typedef that the NT-API prototype expects;
// keeping the ALL-CAPS spelling matches the header and every other
// windows-sys / windows binding in the tree.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::upper_case_acronyms)]

//! `nt_query_dir_probe` — a tiny Win32/NT-API helper that exists ONLY to
//! be launched from inside an `ah agent sandbox --fs-snapshots
//! agentharborfs-interpose` test process so the integration test
//! `e2e_windows_sandbox_interpose_nt_query_directory_respects_whiteouts`
//! in `crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs` can pin
//! the M3.7 `NtQueryDirectoryFile` overlay-aware enumeration end-to-end.
//!
//! Behavior:
//!   `nt_query_dir_probe.exe <workspace_directory_path>`
//!   1. `NtCreateFile(FILE_DIRECTORY_FILE)` on the workspace dir path —
//!      under the shim this routes through the daemon and returns a
//!      daemon-proxied directory HANDLE registered in the shim's
//!      HANDLE map with a non-zero `fd_id` (the M3.7 fix).
//!   2. `NtQueryDirectoryFile(handle, FileDirectoryInformation, ...)`
//!      in a loop until `STATUS_NO_MORE_FILES`, accumulating every
//!      returned `FileName`.  Under the shim this routes through
//!      `Request::DirRead { handle: fd_id }`, which applies the
//!      daemon's upper/lower overlay merge + whiteout filtering.
//!   3. Prints one line per entry to stdout in the form
//!      `ENTRY=<name>`, followed by `DONE` to signal completion.
//!   4. Returns 0 on success; non-zero on any Win32 / NT-API failure.
//!
//! The integration test seeds a workspace with a lower layer holding
//! `A.txt`, `B.txt`, `C.txt`, then asks the daemon to whiteout `B.txt`
//! (or has bash inside the sandbox `rm B.txt`).  The probe enumeration
//! should observe `A.txt` and `C.txt` only — exactly the M3.7
//! contract.  Without the M3.7 fix the kernel-pass-through path would
//! enumerate the backing-store directory directly and the visibility
//! depends on whether the upper layer has any of the files materialized.
//!
//! Why a separate binary?
//! ----------------------
//! The integration test process itself is NOT under the shim — the
//! shim is only injected into the sandboxed child by `ah agent sandbox`.
//! To exercise the daemon-forward NtQueryDirectoryFile path end-to-end
//! we need a process that the sandbox CAN inject into and that
//! deterministically issues `NtCreateFile(FILE_DIRECTORY_FILE)` +
//! `NtQueryDirectoryFile`; bash builtins and PowerShell go through
//! FindFirstFileW (the M3-era code path that has always worked
//! correctly), not the direct NT-API form we need to test.

#![allow(non_snake_case)]
#![allow(non_camel_case_types)]

#[cfg(target_os = "windows")]
use std::ffi::c_void;
#[cfg(target_os = "windows")]
use std::os::windows::ffi::OsStrExt;
#[cfg(target_os = "windows")]
use std::path::PathBuf;

#[cfg(target_os = "windows")]
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};

#[cfg(not(target_os = "windows"))]
fn main() -> std::process::ExitCode {
    std::process::ExitCode::from(1)
}

#[cfg(target_os = "windows")]
type NTSTATUS = i32;

#[cfg(target_os = "windows")]
const STATUS_SUCCESS: NTSTATUS = 0x0000_0000_u32 as i32;
#[cfg(target_os = "windows")]
const STATUS_NO_MORE_FILES: NTSTATUS = 0x8000_0006_u32 as i32;

// NtCreateFile flags
#[cfg(target_os = "windows")]
const FILE_DIRECTORY_FILE: u32 = 0x0000_0001;
#[cfg(target_os = "windows")]
const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x0000_0020;

// DesiredAccess for directory enumeration
#[cfg(target_os = "windows")]
const FILE_LIST_DIRECTORY: u32 = 0x0000_0001;
#[cfg(target_os = "windows")]
const SYNCHRONIZE: u32 = 0x0010_0000;

// ShareAccess
#[cfg(target_os = "windows")]
const FILE_SHARE_READ: u32 = 0x0000_0001;
#[cfg(target_os = "windows")]
const FILE_SHARE_WRITE: u32 = 0x0000_0002;
#[cfg(target_os = "windows")]
const FILE_SHARE_DELETE: u32 = 0x0000_0004;

// CreateDisposition
#[cfg(target_os = "windows")]
const FILE_OPEN: u32 = 1;

// FILE_INFORMATION_CLASS
#[cfg(target_os = "windows")]
const FILE_DIRECTORY_INFORMATION: u32 = 1;

#[cfg(target_os = "windows")]
#[repr(C)]
struct UNICODE_STRING {
    Length: u16,
    MaximumLength: u16,
    Buffer: *mut u16,
}

#[cfg(target_os = "windows")]
#[repr(C)]
struct OBJECT_ATTRIBUTES {
    Length: u32,
    RootDirectory: HANDLE,
    ObjectName: *mut UNICODE_STRING,
    Attributes: u32,
    SecurityDescriptor: *const c_void,
    SecurityQualityOfService: *const c_void,
}

#[cfg(target_os = "windows")]
#[repr(C)]
struct IO_STATUS_BLOCK {
    StatusOrPointer: usize,
    Information: usize,
}

#[cfg(target_os = "windows")]
#[repr(C)]
struct FILE_DIRECTORY_INFORMATION_HEADER {
    NextEntryOffset: u32,
    FileIndex: u32,
    CreationTime: i64,
    LastAccessTime: i64,
    LastWriteTime: i64,
    ChangeTime: i64,
    EndOfFile: i64,
    AllocationSize: i64,
    FileAttributes: u32,
    FileNameLength: u32,
    // followed by FileName: [u16; FileNameLength/2]
}

#[cfg(target_os = "windows")]
#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtCreateFile(
        FileHandle: *mut HANDLE,
        DesiredAccess: u32,
        ObjectAttributes: *const OBJECT_ATTRIBUTES,
        IoStatusBlock: *mut IO_STATUS_BLOCK,
        AllocationSize: *const i64,
        FileAttributes: u32,
        ShareAccess: u32,
        CreateDisposition: u32,
        CreateOptions: u32,
        EaBuffer: *const c_void,
        EaLength: u32,
    ) -> NTSTATUS;

    fn NtQueryDirectoryFile(
        FileHandle: HANDLE,
        Event: HANDLE,
        ApcRoutine: *const c_void,
        ApcContext: *const c_void,
        IoStatusBlock: *mut IO_STATUS_BLOCK,
        FileInformation: *mut c_void,
        Length: u32,
        FileInformationClass: u32,
        ReturnSingleEntry: u8,
        FileName: *const UNICODE_STRING,
        RestartScan: u8,
    ) -> NTSTATUS;
}

/// Convert a DOS-style absolute path (e.g. `C:\foo\bar`) into the NT
/// namespace form (`\??\C:\foo\bar`).  Returns the wide vec backing
/// the UNICODE_STRING.
#[cfg(target_os = "windows")]
fn to_nt_wide(path: &str) -> Vec<u16> {
    let nt_form = if path.starts_with(r"\??\") || path.starts_with(r"\\?\") {
        path.to_string()
    } else {
        format!(r"\??\{}", path)
    };
    let os = std::ffi::OsString::from(nt_form);
    os.encode_wide().collect()
}

#[cfg(target_os = "windows")]
fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 2 {
        tracing::error!("usage: nt_query_dir_probe <workspace_directory_path>");
        return std::process::ExitCode::from(2);
    }
    let path_arg = &args[1];

    // Resolve to absolute against current_dir if relative.
    let cwd = match std::env::current_dir() {
        Ok(p) => p,
        Err(e) => {
            tracing::error!("current_dir failed: {e}");
            return std::process::ExitCode::from(3);
        }
    };
    let absolute: PathBuf = if std::path::Path::new(path_arg).is_absolute() {
        PathBuf::from(path_arg)
    } else {
        cwd.join(path_arg)
    };
    let absolute_str = absolute.to_string_lossy().to_string();

    // Build the OBJECT_ATTRIBUTES.
    let mut wide = to_nt_wide(&absolute_str);
    let unicode_string = UNICODE_STRING {
        Length: (wide.len() * 2) as u16,
        MaximumLength: (wide.len() * 2) as u16,
        Buffer: wide.as_mut_ptr(),
    };
    let oa = OBJECT_ATTRIBUTES {
        Length: std::mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: std::ptr::null_mut(),
        ObjectName: &unicode_string as *const UNICODE_STRING as *mut UNICODE_STRING,
        Attributes: 0,
        SecurityDescriptor: std::ptr::null(),
        SecurityQualityOfService: std::ptr::null(),
    };

    // Open the directory.
    let mut handle: HANDLE = std::ptr::null_mut();
    let mut iosb = IO_STATUS_BLOCK {
        StatusOrPointer: 0,
        Information: 0,
    };
    let status = unsafe {
        NtCreateFile(
            &mut handle,
            FILE_LIST_DIRECTORY | SYNCHRONIZE,
            &oa,
            &mut iosb,
            std::ptr::null(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_OPEN,
            FILE_DIRECTORY_FILE | FILE_SYNCHRONOUS_IO_NONALERT,
            std::ptr::null(),
            0,
        )
    };
    if status != STATUS_SUCCESS {
        tracing::error!(
            "NtCreateFile({absolute_str:?}, FILE_DIRECTORY_FILE) failed: NTSTATUS=0x{:08x}",
            status as u32
        );
        return std::process::ExitCode::from(4);
    }

    // Enumerate with NtQueryDirectoryFile in a loop until
    // STATUS_NO_MORE_FILES.  We allocate a 64 KiB buffer; the M3.7
    // shim writes as many entries as fit and returns
    // STATUS_BUFFER_OVERFLOW only when even one entry doesn't fit.
    // For a workspace with a handful of entries one iteration usually
    // suffices.
    let mut buffer = vec![0u8; 64 * 1024];
    let mut iteration = 0u32;
    loop {
        let mut q_iosb = IO_STATUS_BLOCK {
            StatusOrPointer: 0,
            Information: 0,
        };
        let q_status = unsafe {
            NtQueryDirectoryFile(
                handle,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
                &mut q_iosb,
                buffer.as_mut_ptr() as *mut c_void,
                buffer.len() as u32,
                FILE_DIRECTORY_INFORMATION,
                0, /* ReturnSingleEntry */
                std::ptr::null(),
                if iteration == 0 { 1 } else { 0 }, /* RestartScan on first call */
            )
        };
        iteration += 1;
        if q_status == STATUS_NO_MORE_FILES {
            break;
        }
        if q_status != STATUS_SUCCESS {
            tracing::error!(
                "NtQueryDirectoryFile (iter {iteration}) failed: NTSTATUS=0x{:08x}",
                q_status as u32
            );
            unsafe { CloseHandle(handle) };
            return std::process::ExitCode::from(5);
        }

        // Walk the entries: follow NextEntryOffset until 0.
        let mut offset: usize = 0;
        loop {
            if offset + std::mem::size_of::<FILE_DIRECTORY_INFORMATION_HEADER>() > buffer.len() {
                break;
            }
            let header = unsafe {
                &*(buffer.as_ptr().add(offset) as *const FILE_DIRECTORY_INFORMATION_HEADER)
            };
            let name_len = header.FileNameLength as usize;
            if name_len > 0 {
                let name_off = offset + std::mem::size_of::<FILE_DIRECTORY_INFORMATION_HEADER>();
                let name_chars = name_len / 2;
                let slice = unsafe {
                    std::slice::from_raw_parts(
                        buffer.as_ptr().add(name_off) as *const u16,
                        name_chars,
                    )
                };
                let name = String::from_utf16_lossy(slice);
                println!("ENTRY={name}");
            }
            if header.NextEntryOffset == 0 {
                break;
            }
            offset += header.NextEntryOffset as usize;
        }

        // Defensive bound: stop after a few iterations if the daemon
        // unexpectedly never returns STATUS_NO_MORE_FILES.
        if iteration > 64 {
            tracing::error!(
                "NtQueryDirectoryFile: loop bound exceeded (got {iteration} iterations \
                 without STATUS_NO_MORE_FILES) — likely a daemon bug"
            );
            unsafe { CloseHandle(handle) };
            return std::process::ExitCode::from(6);
        }
    }

    unsafe { CloseHandle(handle) };
    println!("DONE");
    std::process::ExitCode::SUCCESS
}
