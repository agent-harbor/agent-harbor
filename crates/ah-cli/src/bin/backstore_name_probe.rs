// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Windows-only test-helper binary (see the `[[bin]]` block in
// `crates/ah-cli/Cargo.toml`). Its stdout is the wire signal the integration
// test parses. It runs inside a sandboxed child (no tracing subscriber), so
// opt out of the workspace `println!` ban at the file level.
#![allow(clippy::disallowed_methods)]

//! `backstore_name_probe` — pins the shim's backstore-name rewrites end to
//! end. Launched from inside `ah agent sandbox --fs-snapshots
//! agentharborfs-interpose` by
//! `e2e_windows_sandbox_interpose_backstore_paths_never_leak_to_a_process`.
//!
//! Usage: `backstore_name_probe <workspace-relative-path>`.
//!
//! For that path it opens a handle and prints one line per name-returning
//! API — the APIs the 2026-09-25 research-log entry measured returning the
//! session backstore's path:
//!
//! ```text
//! GETCWD=<GetCurrentDirectoryW>
//! GFPNBH_DOS=<GetFinalPathNameByHandleW VOLUME_NAME_DOS>
//! GFPNBH_GUID=…  GFPNBH_NT=…
//! GFIBHEX_NAME=<GetFileInformationByHandleEx FileNameInfo>
//! GFIBHEX_NORMALIZED=<… FileNormalizedNameInfo>
//! NTQIF_NAME=<NtQueryInformationFile FileNameInformation>
//! NTQIF_NORMALIZED=<… FileNormalizedNameInformation>
//! NTQIF_ALL=<… FileAllInformation, its NameInformation member>
//! NTQO_NAME=<NtQueryObject ObjectNameInformation>
//! GETMAPPED=<GetMappedFileNameW of a read-only mapping>
//! DONE
//! ```
//!
//! The test asserts no value contains a backstore marker
//! (`agentharborfs-backstores`); each value should instead name the
//! workspace object. A per-API failure prints `<API>_ERR=…` and does not
//! abort — the test wants every API's outcome in one run.

#[cfg(not(target_os = "windows"))]
fn main() -> std::process::ExitCode {
    std::process::ExitCode::from(1)
}

#[cfg(target_os = "windows")]
fn main() -> std::process::ExitCode {
    win::main()
}

#[cfg(target_os = "windows")]
mod win {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::PathBuf;

    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_NAME_NORMALIZED, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, GetFinalPathNameByHandleW, OPEN_EXISTING,
        VOLUME_NAME_DOS, VOLUME_NAME_GUID, VOLUME_NAME_NT,
    };
    use windows_sys::Win32::System::Environment::GetCurrentDirectoryW;
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_READ, MapViewOfFile, PAGE_READONLY, UnmapViewOfFile,
    };
    use windows_sys::Win32::System::ProcessStatus::GetMappedFileNameW;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    const GENERIC_READ: u32 = 0x8000_0000;
    // FILE_INFO_BY_HANDLE_CLASS
    const FILE_NAME_INFO: i32 = 2;
    const FILE_NORMALIZED_NAME_INFO: i32 = 24;
    // FILE_INFORMATION_CLASS
    const FILE_NAME_INFORMATION: u32 = 9;
    const FILE_NORMALIZED_NAME_INFORMATION: u32 = 48;
    const FILE_ALL_INFORMATION: u32 = 18;
    const FILE_ALL_INFORMATION_NAME_OFFSET: usize = 96;
    // OBJECT_INFORMATION_CLASS
    const OBJECT_NAME_INFORMATION: u32 = 1;

    #[repr(C)]
    struct IoStatusBlock {
        status_or_pointer: usize,
        information: usize,
    }
    #[repr(C)]
    struct UnicodeString {
        length: u16,
        maximum_length: u16,
        buffer: *mut u16,
    }

    unsafe extern "system" {
        fn GetFileInformationByHandleEx(
            h: HANDLE,
            class: i32,
            info: *mut core::ffi::c_void,
            len: u32,
        ) -> i32;
    }
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQueryInformationFile(
            h: HANDLE,
            iosb: *mut IoStatusBlock,
            info: *mut core::ffi::c_void,
            len: u32,
            class: u32,
        ) -> i32;
        fn NtQueryObject(
            h: HANDLE,
            class: u32,
            info: *mut core::ffi::c_void,
            len: u32,
            ret: *mut u32,
        ) -> i32;
    }

    fn to_wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    }

    fn gfpnbh(h: HANDLE, flags: u32) -> Result<String, u32> {
        let needed = unsafe { GetFinalPathNameByHandleW(h, std::ptr::null_mut(), 0, flags) };
        if needed == 0 {
            return Err(unsafe { GetLastError() });
        }
        let mut buf = vec![0u16; needed as usize];
        let n = unsafe { GetFinalPathNameByHandleW(h, buf.as_mut_ptr(), buf.len() as u32, flags) };
        if n == 0 || n as usize > buf.len() {
            return Err(unsafe { GetLastError() });
        }
        Ok(String::from_utf16_lossy(&buf[..n as usize]))
    }

    /// A `FILE_NAME_INFO` / `FILE_NAME_INFORMATION` reply: a u32 length in
    /// bytes followed by the characters. `prefix` skips the earlier members
    /// (`FileAllInformation`).
    fn decode_name(buf: &[u8], prefix: usize) -> String {
        if buf.len() < prefix + 4 {
            return String::new();
        }
        let len = u32::from_le_bytes([
            buf[prefix],
            buf[prefix + 1],
            buf[prefix + 2],
            buf[prefix + 3],
        ]) as usize;
        let end = (prefix + 4 + len).min(buf.len());
        let units: Vec<u16> = buf[prefix + 4..end]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    }

    fn gfibhex(h: HANDLE, class: i32, prefix: usize) -> Result<String, u32> {
        let mut buf = vec![0u8; 8192];
        if unsafe {
            GetFileInformationByHandleEx(h, class, buf.as_mut_ptr() as *mut _, buf.len() as u32)
        } == 0
        {
            return Err(unsafe { GetLastError() });
        }
        Ok(decode_name(&buf, prefix))
    }

    fn ntqif(h: HANDLE, class: u32, prefix: usize) -> Result<String, i32> {
        let mut buf = vec![0u8; 8192];
        let mut iosb = IoStatusBlock {
            status_or_pointer: 0,
            information: 0,
        };
        let st = unsafe {
            NtQueryInformationFile(
                h,
                &mut iosb,
                buf.as_mut_ptr() as *mut _,
                buf.len() as u32,
                class,
            )
        };
        if st < 0 {
            return Err(st);
        }
        Ok(decode_name(&buf, prefix))
    }

    fn ntqo(h: HANDLE) -> Result<String, i32> {
        let mut buf = vec![0u8; 8192];
        let mut ret = 0u32;
        let st = unsafe {
            NtQueryObject(
                h,
                OBJECT_NAME_INFORMATION,
                buf.as_mut_ptr() as *mut _,
                buf.len() as u32,
                &mut ret,
            )
        };
        if st < 0 {
            return Err(st);
        }
        let us = unsafe { &*(buf.as_ptr() as *const UnicodeString) };
        if us.buffer.is_null() || us.length == 0 {
            return Ok(String::new());
        }
        let units = unsafe { std::slice::from_raw_parts(us.buffer, us.length as usize / 2) };
        Ok(String::from_utf16_lossy(units))
    }

    fn get_mapped(h: HANDLE) -> Result<String, u32> {
        let mapping = unsafe {
            CreateFileMappingW(h, std::ptr::null(), PAGE_READONLY, 0, 0, std::ptr::null())
        };
        if mapping.is_null() {
            return Err(unsafe { GetLastError() });
        }
        let view = unsafe { MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 0) };
        if view.Value.is_null() {
            let e = unsafe { GetLastError() };
            unsafe { CloseHandle(mapping) };
            return Err(e);
        }
        let mut buf = vec![0u16; 4096];
        let n = unsafe {
            GetMappedFileNameW(
                GetCurrentProcess(),
                view.Value,
                buf.as_mut_ptr(),
                buf.len() as u32,
            )
        };
        let out = if n == 0 {
            Err(unsafe { GetLastError() })
        } else {
            Ok(String::from_utf16_lossy(&buf[..n as usize]))
        };
        unsafe { UnmapViewOfFile(view) };
        unsafe { CloseHandle(mapping) };
        out
    }

    fn emit<E: std::fmt::Display>(label: &str, r: Result<String, E>) {
        match r {
            Ok(v) => println!("{label}={v}"),
            Err(e) => println!("{label}_ERR={e}"),
        }
    }

    pub(super) fn main() -> std::process::ExitCode {
        let args: Vec<String> = std::env::args().collect();
        if args.len() != 2 {
            eprintln!("usage: backstore_name_probe <workspace-relative-path>");
            return std::process::ExitCode::from(2);
        }
        let mut cwd_buf = vec![0u16; 4096];
        let n = unsafe { GetCurrentDirectoryW(cwd_buf.len() as u32, cwd_buf.as_mut_ptr()) };
        let cwd = std::ffi::OsString::from_wide(&cwd_buf[..n as usize])
            .to_string_lossy()
            .to_string();
        println!("GETCWD={cwd}");

        let target = &args[1];
        let absolute: PathBuf = if std::path::Path::new(target).is_absolute() {
            PathBuf::from(target)
        } else {
            PathBuf::from(&cwd).join(target)
        };
        let is_dir = absolute.is_dir();
        let wide = to_wide(&absolute.to_string_lossy());
        let flags = if is_dir {
            FILE_FLAG_BACKUP_SEMANTICS
        } else {
            0
        };
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                flags,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            println!("OPEN_ERR={}", unsafe { GetLastError() });
            return std::process::ExitCode::from(4);
        }
        println!("OPENED={}", absolute.to_string_lossy());
        emit(
            "GFPNBH_DOS",
            gfpnbh(handle, VOLUME_NAME_DOS | FILE_NAME_NORMALIZED),
        );
        emit(
            "GFPNBH_GUID",
            gfpnbh(handle, VOLUME_NAME_GUID | FILE_NAME_NORMALIZED),
        );
        emit(
            "GFPNBH_NT",
            gfpnbh(handle, VOLUME_NAME_NT | FILE_NAME_NORMALIZED),
        );
        emit("GFIBHEX_NAME", gfibhex(handle, FILE_NAME_INFO, 0));
        emit(
            "GFIBHEX_NORMALIZED",
            gfibhex(handle, FILE_NORMALIZED_NAME_INFO, 0),
        );
        emit("NTQIF_NAME", ntqif(handle, FILE_NAME_INFORMATION, 0));
        emit(
            "NTQIF_NORMALIZED",
            ntqif(handle, FILE_NORMALIZED_NAME_INFORMATION, 0),
        );
        emit(
            "NTQIF_ALL",
            ntqif(
                handle,
                FILE_ALL_INFORMATION,
                FILE_ALL_INFORMATION_NAME_OFFSET,
            ),
        );
        emit("NTQO_NAME", ntqo(handle));
        if !is_dir {
            emit("GETMAPPED", get_mapped(handle));
        }
        unsafe { CloseHandle(handle) };
        println!("DONE");
        std::process::ExitCode::SUCCESS
    }
}
