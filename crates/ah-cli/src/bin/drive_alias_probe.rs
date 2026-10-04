// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Windows-only test-helper binary (see the `[[bin]]` block in
// `crates/ah-cli/Cargo.toml`). Its stdout is the wire signal the integration
// test parses. It runs inside a sandboxed child (no tracing subscriber), so
// opt out of the workspace `println!` ban at the file level.
#![allow(clippy::disallowed_methods)]

//! `drive_alias_probe` — does a drive-letter alias defined **inside** the
//! sandbox (`subst`, `DefineDosDevice`) work as it does on a normal system?
//!
//! `Local-Sandboxing-on-Windows.md` § 1.2 virtualizes such an alias as an
//! entry in the session's private device map (§ 5.8), owned by the session,
//! with every path through it classified by where it leads. This probe is the
//! in-sandbox half of milestone M5 of
//! `milestones/AgentHarborFS/Windows-Sandbox-Transparency.milestones.org`:
//! `e2e_windows_sandbox_drive_aliases_*` in
//! `crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs` run it as
//! several separate processes, so an alias one process defines is used by
//! others after it has exited.
//!
//! Subcommands (each prints `KEY=OK[:detail]` or `KEY=ERR:<win32 code>`):
//!
//! * `guard` — `ALIAS_GUARD=present version=<n>` when the injected interpose
//!   shim intercepts `DefineDosDevice` (exit 0), `ALIAS_GUARD=absent`
//!   (exit 3) otherwise. **Every caller checks this before defining an
//!   alias**: without the shim, `DefineDosDevice` is serviced by CSRSS in the
//!   logon session's device map — the host's — which a test must never touch.
//! * `define <key> <flags-hex> <letter> <target|->` — `DefineDosDeviceW`.
//! * `query <key> <letter>` — `QueryDosDeviceW`; every name it returns,
//!   joined with `|`.
//! * `read <key> <path>` / `write <key> <path> <payload>`.
//! * `ops <key> <dir>` — a fixed battery of operations under `<dir>` (read,
//!   attributes, write + read back, mkdir, rename, delete, listing, a read
//!   relative to `<dir>` as the current directory, and the final path of an
//!   open handle). Run once through an alias and once through the real path
//!   of an identical directory, the two outputs must agree line for line.
//! * `sequence <key> <letter> <target> <subst-exe>` — first touch
//!   `<letter>\` while the letter names nothing, then run `subst <letter>
//!   <target>` as a child and write `<letter>\<key>.txt` from this same,
//!   still-running process: a process that looked at a letter before another
//!   process defined it must see the new alias.
//! * `nt-link <key> <letter> <target>` — `NtCreateSymbolicLinkObject` of
//!   `\??\<letter>`, then a read of `<letter>\seed.txt` through it.
//! * `volume <key> <letter> <path>` — every API that reports which device or
//!   volume a drive letter names, for `<letter>` and for `<path>` on it.
//!   Run once on the host and once in the sandbox, the two outputs must agree
//!   (`Local-Sandboxing-on-Windows.md` § 1.2, § 5.8): `QueryDosDeviceW` /
//!   `QueryDosDeviceA` (all names, and with a buffer too small for them),
//!   `NtQuerySymbolicLinkObject` on `\??\<letter>`, the drive letter's entries
//!   in the `QueryDosDeviceW(NULL)` listing,
//!   `GetVolumeNameForVolumeMountPointW`, `GetVolumePathNameW`,
//!   `GetVolumeInformationW`, `GetDiskFreeSpaceExW`, `GetDriveTypeW` and
//!   `GetLogicalDrives`.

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
    use std::os::windows::ffi::OsStrExt;

    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateDirectoryW, CreateFileW, DefineDosDeviceW, DeleteFileW, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, FindClose, FindFirstFileW, FindNextFileW,
        GetFileAttributesW, GetFinalPathNameByHandleW, INVALID_FILE_ATTRIBUTES, MoveFileExW,
        OPEN_EXISTING, QueryDosDeviceW, ReadFile, WIN32_FIND_DATAW, WriteFile,
    };
    use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
    use windows_sys::Win32::System::ProcessStatus::EnumProcessModules;
    use windows_sys::Win32::System::Threading::{
        CreateProcessW, GetCurrentProcess, GetExitCodeProcess, PROCESS_INFORMATION, STARTUPINFOW,
        WaitForSingleObject,
    };

    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const CREATE_ALWAYS: u32 = 2;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;

    fn to_wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    }

    fn last_error() -> u32 {
        // SAFETY: reads the calling thread's last-error value.
        unsafe { GetLastError() }
    }

    /// The injected interpose shim's alias-guard version, looked up as the
    /// exported `agentharborfs_alias_guard_version` symbol in any module
    /// loaded into this process. `None` when no loaded module exports it.
    fn alias_guard_version() -> Option<u32> {
        let mut modules = vec![std::ptr::null_mut(); 1024];
        let mut needed = 0u32;
        // SAFETY: the buffer is writable for `modules.len()` handles.
        let ok = unsafe {
            EnumProcessModules(
                GetCurrentProcess(),
                modules.as_mut_ptr(),
                (modules.len() * std::mem::size_of::<windows_sys::Win32::Foundation::HMODULE>())
                    as u32,
                &mut needed,
            )
        };
        if ok == 0 {
            return None;
        }
        let count = (needed as usize
            / std::mem::size_of::<windows_sys::Win32::Foundation::HMODULE>())
        .min(modules.len());
        for module in &modules[..count] {
            // SAFETY: `module` is a live module handle of this process.
            let proc = unsafe {
                GetProcAddress(
                    *module,
                    c"agentharborfs_alias_guard_version".as_ptr().cast(),
                )
            };
            if let Some(f) = proc {
                // SAFETY: the shim exports it as `extern "C" fn() -> u32`.
                let f: extern "C" fn() -> u32 = unsafe { std::mem::transmute(f) };
                return Some(f());
            }
        }
        None
    }

    fn open(path: &str, access: u32, disposition: u32) -> Result<HANDLE, u32> {
        let wide = to_wide(path);
        // SAFETY: `wide` is NUL-terminated and outlives the call.
        let h = unsafe {
            CreateFileW(
                wide.as_ptr(),
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                disposition,
                FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            )
        };
        if h == INVALID_HANDLE_VALUE {
            Err(last_error())
        } else {
            Ok(h)
        }
    }

    fn read_file(path: &str) -> Result<String, u32> {
        let h = open(path, GENERIC_READ, OPEN_EXISTING)?;
        let mut buf = vec![0u8; 4096];
        let mut read = 0u32;
        // SAFETY: `h` is a live handle; the buffer is writable for its length.
        let ok = unsafe {
            ReadFile(
                h,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut read,
                std::ptr::null_mut(),
            )
        };
        let err = last_error();
        // SAFETY: closes the handle opened above.
        unsafe { CloseHandle(h) };
        if ok == 0 {
            return Err(err);
        }
        Ok(String::from_utf8_lossy(&buf[..read as usize]).into_owned())
    }

    fn write_file(path: &str, payload: &[u8]) -> Result<(), u32> {
        let h = open(path, GENERIC_WRITE, CREATE_ALWAYS)?;
        let mut written = 0u32;
        // SAFETY: `h` is a live handle; the payload is readable for its length.
        let ok = unsafe {
            WriteFile(
                h,
                payload.as_ptr(),
                payload.len() as u32,
                &mut written,
                std::ptr::null_mut(),
            )
        };
        let err = last_error();
        // SAFETY: closes the handle opened above.
        unsafe { CloseHandle(h) };
        if ok == 0 {
            return Err(err);
        }
        Ok(())
    }

    /// `GetFinalPathNameByHandleW(VOLUME_NAME_DOS)` of `path` opened for read.
    fn final_path(path: &str) -> Result<String, u32> {
        let h = open(path, GENERIC_READ, OPEN_EXISTING)?;
        let mut buf = vec![0u16; 1024];
        // SAFETY: `h` is live; the buffer length is passed in characters.
        let len = unsafe { GetFinalPathNameByHandleW(h, buf.as_mut_ptr(), buf.len() as u32, 0) };
        let err = last_error();
        // SAFETY: closes the handle opened above.
        unsafe { CloseHandle(h) };
        if len == 0 || len as usize >= buf.len() {
            return Err(err);
        }
        Ok(String::from_utf16_lossy(&buf[..len as usize]))
    }

    /// Names `FindFirstFileW(<dir>\*)` lists (without `.` / `..`), sorted.
    fn list(dir: &str) -> Result<Vec<String>, u32> {
        let pattern = to_wide(&format!(r"{}\*", dir.trim_end_matches('\\')));
        // SAFETY: an all-zero WIN32_FIND_DATAW is a valid output buffer.
        let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
        // SAFETY: `pattern` is NUL-terminated; `data` is writable.
        let h = unsafe { FindFirstFileW(pattern.as_ptr(), &mut data) };
        if h == INVALID_HANDLE_VALUE {
            return Err(last_error());
        }
        let mut names = Vec::new();
        loop {
            let len = data.cFileName.iter().position(|&c| c == 0).unwrap_or(data.cFileName.len());
            let name = String::from_utf16_lossy(&data.cFileName[..len]);
            if name != "." && name != ".." {
                names.push(name);
            }
            // SAFETY: `h` is a live find handle; `data` is writable.
            if unsafe { FindNextFileW(h, &mut data) } == 0 {
                break;
            }
        }
        // SAFETY: closes the find handle opened above.
        unsafe { FindClose(h) };
        names.sort();
        Ok(names)
    }

    fn query(letter: &str) -> Result<String, u32> {
        let wide = to_wide(letter);
        let mut buf = vec![0u16; 4096];
        // SAFETY: `wide` is NUL-terminated; the buffer length is in characters.
        let len = unsafe { QueryDosDeviceW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
        if len == 0 {
            return Err(last_error());
        }
        let names: Vec<String> = buf[..len as usize]
            .split(|&c| c == 0)
            .filter(|s| !s.is_empty())
            .map(String::from_utf16_lossy)
            .collect();
        Ok(names.join("|"))
    }

    fn print_result<T: std::fmt::Display>(key: &str, result: Result<T, u32>) {
        match result {
            Ok(detail) => {
                let detail = detail.to_string();
                if detail.is_empty() {
                    println!("{key}=OK");
                } else {
                    println!("{key}=OK:{detail}");
                }
            }
            Err(code) => println!("{key}=ERR:{code}"),
        }
    }

    fn bool_result(ok: i32) -> Result<String, u32> {
        if ok == 0 {
            Err(last_error())
        } else {
            Ok(String::new())
        }
    }

    /// The operation battery of `ops`. Every key is relative to `<key>_`.
    fn ops(key: &str, dir: &str) {
        let dir = dir.trim_end_matches('\\');
        let p = |name: &str| format!(r"{dir}\{name}");
        print_result(&format!("{key}_READ"), read_file(&p("seed.txt")));
        let wide_seed = to_wide(&p("seed.txt"));
        // SAFETY: `wide_seed` is NUL-terminated.
        let attrs = unsafe { GetFileAttributesW(wide_seed.as_ptr()) };
        if attrs == INVALID_FILE_ATTRIBUTES {
            println!("{key}_ATTR=ERR:{}", last_error());
        } else {
            println!("{key}_ATTR=OK:{attrs:#x}");
        }
        print_result(
            &format!("{key}_WRITE"),
            write_file(&p("new.txt"), b"NEW").map(|()| String::new()),
        );
        print_result(&format!("{key}_READBACK"), read_file(&p("new.txt")));
        let wide_dir = to_wide(&p("newdir"));
        // SAFETY: `wide_dir` is NUL-terminated.
        print_result(
            &format!("{key}_MKDIR"),
            bool_result(unsafe { CreateDirectoryW(wide_dir.as_ptr(), std::ptr::null()) }),
        );
        let from = to_wide(&p("new.txt"));
        let to = to_wide(&p("renamed.txt"));
        // SAFETY: both names are NUL-terminated.
        print_result(
            &format!("{key}_RENAME"),
            bool_result(unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) }),
        );
        let doomed = to_wide(&p("doomed.txt"));
        // SAFETY: `doomed` is NUL-terminated.
        print_result(
            &format!("{key}_DELETE"),
            bool_result(unsafe { DeleteFileW(doomed.as_ptr()) }),
        );
        print_result(
            &format!("{key}_LIST"),
            list(dir).map(|names| names.join(",")),
        );
        // A path relative to the alias as the current directory: what
        // `subst X: … && cd /d X:\ && build` does.
        let cwd_before = std::env::current_dir().ok();
        match std::env::set_current_dir(format!(r"{dir}\")) {
            Ok(()) => print_result(&format!("{key}_CWDREAD"), read_file("seed.txt")),
            Err(e) => println!("{key}_CWDREAD=ERR:cd:{}", e.raw_os_error().unwrap_or(-1)),
        }
        if let Some(cwd) = cwd_before {
            let _ = std::env::set_current_dir(cwd);
        }
        print_result(&format!("{key}_FINAL"), final_path(&p("seed.txt")));
    }

    /// Run `<exe> <args>` and wait for it; the exit code.
    fn run_child(exe: &str, args: &str) -> Result<u32, u32> {
        let mut cmd = to_wide(&format!("\"{exe}\" {args}"));
        // SAFETY: an all-zero STARTUPINFOW with `cb` set is a valid input.
        let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
        si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        // SAFETY: an all-zero PROCESS_INFORMATION is a valid output buffer.
        let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: `cmd` is a writable NUL-terminated command line.
        let ok = unsafe {
            CreateProcessW(
                std::ptr::null(),
                cmd.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                0,
                std::ptr::null(),
                std::ptr::null(),
                &si,
                &mut pi,
            )
        };
        if ok == 0 {
            return Err(last_error());
        }
        let mut code = 0u32;
        // SAFETY: the handles are live and closed below.
        unsafe {
            if WaitForSingleObject(pi.hProcess, 120_000) != WAIT_OBJECT_0 {
                CloseHandle(pi.hThread);
                CloseHandle(pi.hProcess);
                return Err(1460); // ERROR_TIMEOUT
            }
            GetExitCodeProcess(pi.hProcess, &mut code);
            CloseHandle(pi.hThread);
            CloseHandle(pi.hProcess);
        }
        Ok(code)
    }

    #[repr(C)]
    struct UnicodeString {
        length: u16,
        maximum_length: u16,
        buffer: *mut u16,
    }

    #[repr(C)]
    struct ObjectAttributes {
        length: u32,
        root_directory: HANDLE,
        object_name: *mut UnicodeString,
        attributes: u32,
        security_descriptor: *mut core::ffi::c_void,
        security_quality_of_service: *mut core::ffi::c_void,
    }

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtCreateSymbolicLinkObject(
            link_handle: *mut HANDLE,
            desired_access: u32,
            object_attributes: *mut ObjectAttributes,
            link_target: *mut UnicodeString,
        ) -> i32;
    }

    /// `NtCreateSymbolicLinkObject(\??\<letter>, <target>)` — the
    /// object-manager primitive under a drive-letter alias. The link lives
    /// while the returned handle is open.
    fn nt_create_drive_link(letter: &str, target: &str) -> Result<HANDLE, u32> {
        const SYMBOLIC_LINK_ALL_ACCESS: u32 = 0x000F_0001;
        const OBJ_CASE_INSENSITIVE: u32 = 0x40;
        let mut name: Vec<u16> = format!(r"\??\{letter}").encode_utf16().collect();
        let mut target: Vec<u16> = target.encode_utf16().collect();
        let mut name_us = UnicodeString {
            length: (name.len() * 2) as u16,
            maximum_length: (name.len() * 2) as u16,
            buffer: name.as_mut_ptr(),
        };
        let mut target_us = UnicodeString {
            length: (target.len() * 2) as u16,
            maximum_length: (target.len() * 2) as u16,
            buffer: target.as_mut_ptr(),
        };
        let mut attrs = ObjectAttributes {
            length: std::mem::size_of::<ObjectAttributes>() as u32,
            root_directory: std::ptr::null_mut(),
            object_name: &mut name_us,
            attributes: OBJ_CASE_INSENSITIVE,
            security_descriptor: std::ptr::null_mut(),
            security_quality_of_service: std::ptr::null_mut(),
        };
        let mut handle: HANDLE = std::ptr::null_mut();
        // SAFETY: every pointer is live for the call.
        let status = unsafe {
            NtCreateSymbolicLinkObject(
                &mut handle,
                SYMBOLIC_LINK_ALL_ACCESS,
                &mut attrs,
                &mut target_us,
            )
        };
        if status < 0 {
            Err(status as u32)
        } else {
            Ok(handle)
        }
    }

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtOpenSymbolicLinkObject(
            link_handle: *mut HANDLE,
            desired_access: u32,
            object_attributes: *mut ObjectAttributes,
        ) -> i32;
        fn NtQuerySymbolicLinkObject(
            link_handle: HANDLE,
            link_target: *mut UnicodeString,
            returned_length: *mut u32,
        ) -> i32;
    }

    /// `NtQuerySymbolicLinkObject` on `\??\<letter>`: the link's active target,
    /// its `Length` and the returned length, or the failing NTSTATUS.
    fn nt_query_drive_link(letter: &str) -> Result<String, String> {
        const SYMBOLIC_LINK_QUERY: u32 = 0x0001;
        const OBJ_CASE_INSENSITIVE: u32 = 0x40;
        let mut name: Vec<u16> = format!(r"\??\{letter}").encode_utf16().collect();
        let mut name_us = UnicodeString {
            length: (name.len() * 2) as u16,
            maximum_length: (name.len() * 2) as u16,
            buffer: name.as_mut_ptr(),
        };
        let mut attrs = ObjectAttributes {
            length: std::mem::size_of::<ObjectAttributes>() as u32,
            root_directory: std::ptr::null_mut(),
            object_name: &mut name_us,
            attributes: OBJ_CASE_INSENSITIVE,
            security_descriptor: std::ptr::null_mut(),
            security_quality_of_service: std::ptr::null_mut(),
        };
        let mut handle: HANDLE = std::ptr::null_mut();
        // SAFETY: every pointer is live for the call.
        let status =
            unsafe { NtOpenSymbolicLinkObject(&mut handle, SYMBOLIC_LINK_QUERY, &mut attrs) };
        if status < 0 {
            return Err(format!("open:{:#010x}", status as u32));
        }
        let mut buf = vec![0u16; 2048];
        let mut target = UnicodeString {
            length: 0,
            maximum_length: (buf.len() * 2) as u16,
            buffer: buf.as_mut_ptr(),
        };
        let mut returned = 0u32;
        // SAFETY: `handle` is live; `target` describes `buf`.
        let status = unsafe { NtQuerySymbolicLinkObject(handle, &mut target, &mut returned) };
        // SAFETY: closes the link handle opened above.
        unsafe { CloseHandle(handle) };
        if status < 0 {
            return Err(format!("query:{:#010x}", status as u32));
        }
        // `Length` covers the active target and the returned length the whole
        // stored value (a NUL, or every stacked `DefineDosDevice` target).
        Ok(format!(
            "{} length={} returned={returned}",
            String::from_utf16_lossy(&buf[..target.length as usize / 2]),
            target.length
        ))
    }

    /// A `NUL`-separated, double-`NUL`-terminated name list, `|`-joined.
    fn multi_string<T: Copy + PartialEq + Default>(
        buf: &[T],
        to: impl Fn(&[T]) -> String,
    ) -> String {
        buf.split(|c| *c == T::default())
            .filter(|s| !s.is_empty())
            .map(to)
            .collect::<Vec<_>>()
            .join("|")
    }

    /// The `volume` battery (see the module docs). Every key is relative to
    /// `<key>_`.
    fn volume(key: &str, letter: &str, path: &str) {
        use windows_sys::Win32::Storage::FileSystem::{
            GetDriveTypeW, GetVolumeInformationW, GetVolumeNameForVolumeMountPointW,
            GetVolumePathNameW, QueryDosDeviceA,
        };
        let letter = letter.trim_end_matches(['\\', ':']).to_ascii_uppercase() + ":";
        let root = format!(r"{letter}\");
        print_result(&format!("{key}_QDD_W"), query(&letter));
        let ansi: Vec<u8> = letter.bytes().chain(Some(0)).collect();
        let mut abuf = vec![0u8; 4096];
        // SAFETY: `ansi` is NUL-terminated; the buffer length is in characters.
        let len = unsafe { QueryDosDeviceA(ansi.as_ptr(), abuf.as_mut_ptr(), abuf.len() as u32) };
        print_result(
            &format!("{key}_QDD_A"),
            if len == 0 {
                Err(last_error())
            } else {
                Ok(multi_string(&abuf[..len as usize], |s| {
                    String::from_utf8_lossy(s).into_owned()
                }))
            },
        );
        // A buffer too small for the answer fails the call, on any system.
        let wide = to_wide(&letter);
        let mut small = [0u16; 4];
        // SAFETY: as above.
        let len = unsafe { QueryDosDeviceW(wide.as_ptr(), small.as_mut_ptr(), small.len() as u32) };
        print_result(
            &format!("{key}_QDD_SMALL"),
            if len == 0 {
                Err(last_error())
            } else {
                Ok(format!("len={len}"))
            },
        );
        match nt_query_drive_link(&letter) {
            Ok(target) => println!("{key}_NT_LINK=OK:{target}"),
            Err(e) => println!("{key}_NT_LINK=ERR:{e}"),
        }
        // `QueryDosDeviceW(NULL)`: how often the letter is listed.
        let mut list = vec![0u16; 1 << 20];
        // SAFETY: a null name lists every DOS device; the length is in characters.
        let len =
            unsafe { QueryDosDeviceW(std::ptr::null(), list.as_mut_ptr(), list.len() as u32) };
        print_result(
            &format!("{key}_QDD_LIST"),
            if len == 0 {
                Err(last_error())
            } else {
                let names = multi_string(&list[..len as usize], String::from_utf16_lossy);
                let count = names.split('|').filter(|n| n.eq_ignore_ascii_case(&letter)).count();
                Ok(format!("{letter}x{count}"))
            },
        );
        let wroot = to_wide(&root);
        let mut vbuf = vec![0u16; 260];
        // SAFETY: `wroot` is NUL-terminated; the length is in characters.
        let ok = unsafe {
            GetVolumeNameForVolumeMountPointW(wroot.as_ptr(), vbuf.as_mut_ptr(), vbuf.len() as u32)
        };
        print_result(
            &format!("{key}_VOLUME_NAME"),
            if ok == 0 {
                Err(last_error())
            } else {
                Ok(multi_string(&vbuf, String::from_utf16_lossy))
            },
        );
        // A buffer too small for a volume GUID path.
        let mut vsmall = [0u16; 10];
        // SAFETY: as above.
        let ok = unsafe {
            GetVolumeNameForVolumeMountPointW(
                wroot.as_ptr(),
                vsmall.as_mut_ptr(),
                vsmall.len() as u32,
            )
        };
        print_result(
            &format!("{key}_VOLUME_NAME_SMALL"),
            if ok == 0 {
                Err(last_error())
            } else {
                Ok(String::new())
            },
        );
        let wpath = to_wide(path);
        let mut pbuf = vec![0u16; 1024];
        // SAFETY: `wpath` is NUL-terminated; the length is in characters.
        let ok =
            unsafe { GetVolumePathNameW(wpath.as_ptr(), pbuf.as_mut_ptr(), pbuf.len() as u32) };
        print_result(
            &format!("{key}_VOLUME_PATH"),
            if ok == 0 {
                Err(last_error())
            } else {
                Ok(multi_string(&pbuf, String::from_utf16_lossy))
            },
        );
        // A buffer too small for the mount point.
        let mut psmall = [0u16; 2];
        // SAFETY: as above.
        let ok =
            unsafe { GetVolumePathNameW(wpath.as_ptr(), psmall.as_mut_ptr(), psmall.len() as u32) };
        print_result(
            &format!("{key}_VOLUME_PATH_SMALL"),
            if ok == 0 {
                Err(last_error())
            } else {
                Ok(String::new())
            },
        );
        let mut label = vec![0u16; 261];
        let mut fs_name = vec![0u16; 261];
        let (mut serial, mut max_component, mut flags) = (0u32, 0u32, 0u32);
        // SAFETY: every output buffer is writable for the length passed.
        let ok = unsafe {
            GetVolumeInformationW(
                wroot.as_ptr(),
                label.as_mut_ptr(),
                label.len() as u32,
                &mut serial,
                &mut max_component,
                &mut flags,
                fs_name.as_mut_ptr(),
                fs_name.len() as u32,
            )
        };
        print_result(
            &format!("{key}_VOLUME_INFO"),
            if ok == 0 {
                Err(last_error())
            } else {
                Ok(format!(
                    "fs={} serial={serial:#010x} flags={flags:#010x} max={max_component} label={}",
                    multi_string(&fs_name, String::from_utf16_lossy),
                    multi_string(&label, String::from_utf16_lossy)
                ))
            },
        );
        let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
        // SAFETY: `wroot` is NUL-terminated; the outputs are writable.
        let ok = unsafe {
            windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
                wroot.as_ptr(),
                &mut avail,
                &mut total,
                &mut free,
            )
        };
        print_result(
            &format!("{key}_DISK_TOTAL"),
            if ok == 0 {
                Err(last_error())
            } else {
                Ok(format!("{total}"))
            },
        );
        // SAFETY: `wroot` is NUL-terminated.
        let drive_type = unsafe { GetDriveTypeW(wroot.as_ptr()) };
        println!("{key}_DRIVE_TYPE=OK:{drive_type}");
        // `GetLogicalDrives`: is the letter's bit set?
        // SAFETY: no arguments.
        let drives = unsafe { windows_sys::Win32::Storage::FileSystem::GetLogicalDrives() };
        let bit = u32::from(letter.as_bytes()[0] - b'A');
        println!("{key}_LOGICAL_DRIVE=OK:{}", (drives >> bit) & 1);
    }

    fn require_guard() -> bool {
        if alias_guard_version().is_some() {
            true
        } else {
            println!("ALIAS_GUARD=absent");
            false
        }
    }

    pub(super) fn main() -> std::process::ExitCode {
        let args: Vec<String> = std::env::args().collect();
        let arg = |i: usize| args.get(i).cloned().unwrap_or_default();
        match arg(1).as_str() {
            "guard" => match alias_guard_version() {
                Some(v) => {
                    println!("ALIAS_GUARD=present version={v}");
                    std::process::ExitCode::SUCCESS
                }
                None => {
                    println!("ALIAS_GUARD=absent");
                    std::process::ExitCode::from(3)
                }
            },
            "define" => {
                if !require_guard() {
                    return std::process::ExitCode::from(3);
                }
                let flags = u32::from_str_radix(arg(3).trim_start_matches("0x"), 16).unwrap_or(0);
                let letter = to_wide(&arg(4));
                let target = arg(5);
                let target_w = to_wide(&target);
                let target_ptr = if target == "-" {
                    std::ptr::null()
                } else {
                    target_w.as_ptr()
                };
                // SAFETY: both strings are NUL-terminated (or the target null).
                let ok = unsafe { DefineDosDeviceW(flags, letter.as_ptr(), target_ptr) };
                print_result(&arg(2), bool_result(ok));
                std::process::ExitCode::SUCCESS
            }
            "query" => {
                print_result(&arg(2), query(&arg(3)));
                std::process::ExitCode::SUCCESS
            }
            "volume" => {
                volume(&arg(2), &arg(3), &arg(4));
                std::process::ExitCode::SUCCESS
            }
            "read" => {
                print_result(&arg(2), read_file(&arg(3)));
                std::process::ExitCode::SUCCESS
            }
            "write" => {
                print_result(
                    &arg(2),
                    write_file(&arg(3), arg(4).as_bytes()).map(|()| String::new()),
                );
                std::process::ExitCode::SUCCESS
            }
            "ops" => {
                ops(&arg(2), &arg(3));
                std::process::ExitCode::SUCCESS
            }
            "sequence" => {
                if !require_guard() {
                    return std::process::ExitCode::from(3);
                }
                let (key, letter, target, subst) = (arg(2), arg(3), arg(4), arg(5));
                // Look at the letter while it names nothing.
                print_result(
                    &format!("{key}_BEFORE"),
                    read_file(&format!(r"{letter}\seed.txt")),
                );
                // Another process defines it.
                print_result(
                    &format!("{key}_SUBST"),
                    run_child(&subst, &format!("{letter} \"{target}\""))
                        .map(|c| format!("exit={c}")),
                );
                // This process uses it.
                print_result(
                    &format!("{key}_WRITE"),
                    write_file(&format!(r"{letter}\{key}.txt"), key.as_bytes())
                        .map(|()| String::new()),
                );
                std::process::ExitCode::SUCCESS
            }
            "nt-link" => {
                if !require_guard() {
                    return std::process::ExitCode::from(3);
                }
                let (key, letter, target) = (arg(2), arg(3), arg(4));
                match nt_create_drive_link(&letter, &target) {
                    Ok(handle) => {
                        println!("{key}=OK");
                        print_result(
                            &format!("{key}_READ"),
                            read_file(&format!(r"{letter}\seed.txt")),
                        );
                        // SAFETY: closes the link handle created above.
                        unsafe { CloseHandle(handle) };
                    }
                    Err(status) => println!("{key}=ERR:{status:#010x}"),
                }
                std::process::ExitCode::SUCCESS
            }
            other => {
                eprintln!("drive_alias_probe: unknown subcommand {other:?}");
                std::process::ExitCode::from(2)
            }
        }
    }
}
