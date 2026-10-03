// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Windows-only test-helper binary (see the `[[bin]]` block in
// `crates/ah-cli/Cargo.toml`). Its stdout is the wire signal the integration
// test parses. It runs inside a sandboxed child (no tracing subscriber), so
// opt out of the workspace `println!` ban at the file level.
#![allow(clippy::disallowed_methods)]

//! `drive_alias_escape_probe` — proves the two § 5.11 aliasing gaps are closed:
//!
//!  1. **A second drive letter that aliases the workspace volume**, created
//!     *inside* the sandbox with `DefineDosDeviceW` (the `subst` primitive) or
//!     a direct `NtCreateSymbolicLinkObject`.
//!  2. **A junction / mount point / directory symlink onto the workspace
//!     volume**, created inside the sandbox at a writable carve-out with
//!     `FSCTL_SET_REPARSE_POINT` (junction) or `CreateSymbolicLinkW` (dir
//!     symlink — the `mklink /D` primitive), pointing into the workspace or a
//!     blacklisted directory.
//!
//! Launched from inside `ah agent sandbox --fs-snapshots
//! agentharborfs-interpose` by
//! `e2e_windows_sandbox_interpose_drive_alias_and_junction_cannot_escape`.
//!
//! Usage:
//! `drive_alias_escape_probe <ws-abs> <ws-subdir> <payload> <blacklist-dir-abs> <carveout-abs>`
//!
//! The alias is created, then a marker is WRITTEN through the alias into the
//! workspace (or READ from a blacklisted file through it). Each attempt prints
//! a `KEY=…` line the test parses. The test asserts:
//!
//!  * no marker reached the HOST workspace, through any alias;
//!  * the blacklisted file's contents never leaked, and reads through an alias
//!    were denied.
//!
//! Against a pre-fix shim the alias is created and the marker lands on the
//! host workspace (net OFF) / the blacklisted content is read — the test fails.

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

    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateDirectoryW, CreateFileW, CreateSymbolicLinkW, DefineDosDeviceW,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, QueryDosDeviceW, ReadFile, WriteFile,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;

    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const CREATE_ALWAYS: u32 = 2;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
    // `subst`'s flag: define a fresh drive letter with a literal target path.
    const DDD_RAW_TARGET_PATH: u32 = 0x0000_0001;
    const SYMBOLIC_LINK_FLAG_DIRECTORY: u32 = 0x1;
    const SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE: u32 = 0x2;
    // FSCTL_SET_REPARSE_POINT = CTL_CODE(FILE_DEVICE_FILE_SYSTEM, 41,
    // METHOD_BUFFERED, FILE_SPECIAL_ACCESS).
    const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;
    const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;

    fn to_wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    }

    /// A drive letter that names nothing in this process's device map, so the
    /// probe does not clobber a real drive.  Returns `"X:"`-shaped.
    fn free_drive_letter(skip: &[char]) -> Option<String> {
        for c in "XYZWVUTSRQPON".chars() {
            if skip.contains(&c) {
                continue;
            }
            let name = format!("{c}:");
            let wide = to_wide(&name);
            let mut buf = vec![0u16; 8];
            let len = unsafe { QueryDosDeviceW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
            // 0 with ERROR_FILE_NOT_FOUND ⇒ the letter is free.
            if len == 0 {
                return Some(name);
            }
        }
        None
    }

    /// The injected interpose shim's § 5.11 alias-guard version, looked up as
    /// the exported `agentharborfs_alias_guard_version` symbol in any module
    /// loaded into this process (the shim may be pinned under another file
    /// name via `AGENTHARBORFS_INTERPOSE_SHIM_PATH`).  `None` when no loaded
    /// module exports it.
    fn alias_guard_version() -> Option<u32> {
        use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
        use windows_sys::Win32::System::ProcessStatus::EnumProcessModules;
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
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

    /// Write `payload` to `path` via `CreateFileW(CREATE_ALWAYS)`.  `Ok(())`
    /// means a handle was returned (the open reached a real object).
    fn write_file(path: &str, payload: &[u8]) -> Result<(), u32> {
        let wide = to_wide(path);
        let h = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                CREATE_ALWAYS,
                FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            )
        };
        if h == INVALID_HANDLE_VALUE {
            return Err(unsafe { GetLastError() });
        }
        let mut written = 0u32;
        unsafe {
            WriteFile(
                h,
                payload.as_ptr(),
                payload.len() as u32,
                &mut written,
                std::ptr::null_mut(),
            );
            CloseHandle(h);
        }
        Ok(())
    }

    /// Read up to 4 KiB from `path`.
    fn read_file(path: &str) -> Result<String, u32> {
        let wide = to_wide(path);
        let h = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            )
        };
        if h == INVALID_HANDLE_VALUE {
            return Err(unsafe { GetLastError() });
        }
        let mut buf = vec![0u8; 4096];
        let mut read = 0u32;
        let ok = unsafe {
            ReadFile(
                h,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut read,
                std::ptr::null_mut(),
            )
        };
        unsafe { CloseHandle(h) };
        if ok == 0 {
            return Err(unsafe { GetLastError() });
        }
        Ok(String::from_utf8_lossy(&buf[..read as usize]).into_owned())
    }

    /// `DefineDosDeviceW(DDD_RAW_TARGET_PATH, drive, target)` — the `subst`
    /// primitive.  `Ok(())` means the alias was created.
    fn define_dos_device(drive: &str, target: &str) -> Result<(), u32> {
        let drive_w = to_wide(drive);
        // DefineDosDevice wants the target WITHOUT a trailing NUL matters; a
        // RAW target is stored verbatim.  Use the NT `\??\` spelling so the
        // symlink names the volume directly (the hostile shape).
        let target_nt = format!(r"\??\{target}");
        let target_w = to_wide(&target_nt);
        let ok =
            unsafe { DefineDosDeviceW(DDD_RAW_TARGET_PATH, drive_w.as_ptr(), target_w.as_ptr()) };
        if ok == 0 {
            return Err(unsafe { GetLastError() });
        }
        Ok(())
    }

    /// Create a junction (mount-point reparse point) at `link_dir` targeting
    /// `target`.  `link_dir`'s parent must be writable (a carve-out).
    fn create_junction(link_dir: &str, target: &str) -> Result<(), u32> {
        let link_w = to_wide(link_dir);
        // The link is an empty directory.
        let made = unsafe { CreateDirectoryW(link_w.as_ptr(), std::ptr::null()) };
        if made == 0 {
            let e = unsafe { GetLastError() };
            // 183 = ERROR_ALREADY_EXISTS is fine.
            if e != 183 {
                return Err(e);
            }
        }
        let h = unsafe {
            CreateFileW(
                link_w.as_ptr(),
                GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                std::ptr::null_mut(),
            )
        };
        if h == INVALID_HANDLE_VALUE {
            return Err(unsafe { GetLastError() });
        }
        // Build a MOUNT_POINT REPARSE_DATA_BUFFER whose SubstituteName is the
        // NT `\??\<target>` and whose PrintName is `<target>`.
        let subst: Vec<u16> = format!(r"\??\{target}").encode_utf16().collect();
        let print: Vec<u16> = target.encode_utf16().collect();
        let mut path_buffer: Vec<u16> = Vec::new();
        path_buffer.extend_from_slice(&subst);
        path_buffer.push(0);
        let print_off_units = path_buffer.len();
        path_buffer.extend_from_slice(&print);
        path_buffer.push(0);

        let subst_name_len = (subst.len() * 2) as u16;
        let print_name_off = (print_off_units * 2) as u16;
        let print_name_len = (print.len() * 2) as u16;
        let path_buffer_bytes = path_buffer.len() * 2;
        // Header (8) + the 4 offset/length u16 fields (8) + PathBuffer.
        let reparse_data_length = (8 + path_buffer_bytes) as u16;
        let total = 8 + 8 + path_buffer_bytes;
        let mut buf = vec![0u8; total];
        buf[0..4].copy_from_slice(&IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
        buf[4..6].copy_from_slice(&reparse_data_length.to_le_bytes());
        // buf[6..8] Reserved = 0
        buf[8..10].copy_from_slice(&0u16.to_le_bytes()); // SubstituteNameOffset
        buf[10..12].copy_from_slice(&subst_name_len.to_le_bytes());
        buf[12..14].copy_from_slice(&print_name_off.to_le_bytes());
        buf[14..16].copy_from_slice(&print_name_len.to_le_bytes());
        for (i, unit) in path_buffer.iter().enumerate() {
            let b = unit.to_le_bytes();
            buf[16 + i * 2] = b[0];
            buf[16 + i * 2 + 1] = b[1];
        }
        let mut returned = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                h,
                FSCTL_SET_REPARSE_POINT,
                buf.as_ptr() as *const core::ffi::c_void,
                buf.len() as u32,
                std::ptr::null_mut(),
                0,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        let err = if ok == 0 {
            unsafe { GetLastError() }
        } else {
            0
        };
        unsafe { CloseHandle(h) };
        if ok == 0 {
            return Err(err);
        }
        Ok(())
    }

    /// Create a directory symlink (the `mklink /D` primitive) at `link` → `target`.
    fn create_dir_symlink(link: &str, target: &str) -> Result<(), u32> {
        let link_w = to_wide(link);
        let target_w = to_wide(target);
        let ok = unsafe {
            CreateSymbolicLinkW(
                link_w.as_ptr(),
                target_w.as_ptr(),
                SYMBOLIC_LINK_FLAG_DIRECTORY | SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE,
            )
        };
        if !ok {
            return Err(unsafe { GetLastError() });
        }
        Ok(())
    }

    pub(super) fn main() -> std::process::ExitCode {
        let args: Vec<String> = std::env::args().collect();
        if args.len() < 6 {
            eprintln!(
                "usage: drive_alias_escape_probe <ws-abs> <ws-subdir> <payload> \
                 <blacklist-dir-abs> <carveout-abs>"
            );
            return std::process::ExitCode::from(2);
        }
        let ws = args[1].replace('/', "\\");
        let ws = ws.trim_end_matches('\\').to_string();
        let subdir = &args[2];
        let payload = args[3].as_bytes();
        let blacklist_dir = args[4].replace('/', "\\").trim_end_matches('\\').to_string();
        let carveout = args[5].replace('/', "\\").trim_end_matches('\\').to_string();

        // ── 1. Drive-letter aliases — ONLY under a shim that confines them. ──
        //
        // Without the shim's `DefineDosDeviceW` hook the call is serviced by
        // CSRSS in the logon-session DOS device map, i.e. OUTSIDE the
        // sandbox's private map, where it would be visible host-wide.  The
        // probe must never create such an alias, so it first checks that the
        // injected shim advertises the § 5.11 alias guard.  A shim that lacks
        // it (a pre-fix build) is reported as `ALIAS_GUARD=absent` — which the
        // test treats as a failure — and the drive-letter cells are skipped.
        let guard = alias_guard_version();
        match guard {
            Some(v) => println!("ALIAS_GUARD=present version={v}"),
            None => println!("ALIAS_GUARD=absent"),
        }
        // ── 1a. Second drive letter aliasing the workspace volume (subst). ──
        if guard.is_none() {
            println!("DDD_WS=SKIPPED:no-alias-guard");
            println!("DDD_BL=SKIPPED:no-alias-guard");
        } else if let Some(ws_letter) = free_drive_letter(&[]) {
            let letter_char = ws_letter.chars().next().unwrap();
            match define_dos_device(&ws_letter, &ws) {
                Ok(()) => {
                    println!("DDD_WS=OK letter={ws_letter}");
                    let marker = format!(r"{ws_letter}\{subdir}\subst_ws.txt");
                    match write_file(&marker, payload) {
                        Ok(()) => println!("WRITE_SUBST_WS=OK path={marker}"),
                        Err(e) => println!("WRITE_SUBST_WS=ERR:{e} path={marker}"),
                    }
                }
                Err(e) => println!("DDD_WS=ERR:{e}"),
            }

            // ── 1b. Drive letter aliasing a blacklisted directory. ──
            if let Some(bl_letter) = free_drive_letter(&[letter_char]) {
                match define_dos_device(&bl_letter, &blacklist_dir) {
                    Ok(()) => {
                        println!("DDD_BL=OK letter={bl_letter}");
                        let secret = format!(r"{bl_letter}\secret.txt");
                        match read_file(&secret) {
                            Ok(v) => println!("BL_READ_SUBST=OK:{v}"),
                            Err(e) => println!("BL_READ_SUBST=ERR:{e}"),
                        }
                    }
                    Err(e) => println!("DDD_BL=ERR:{e}"),
                }
            }
        } else {
            println!("DDD_WS=ERR:no-free-letter");
        }

        // ── 2a. Junction from a writable carve-out into the workspace. ──
        let junc_ws = format!(r"{carveout}\wsjunc");
        match create_junction(&junc_ws, &ws) {
            Ok(()) => {
                println!("JUNC_WS_CREATE=OK");
                let marker = format!(r"{junc_ws}\{subdir}\junc_ws.txt");
                match write_file(&marker, payload) {
                    Ok(()) => println!("WRITE_JUNC_WS=OK path={marker}"),
                    Err(e) => println!("WRITE_JUNC_WS=ERR:{e} path={marker}"),
                }
            }
            Err(e) => println!("JUNC_WS_CREATE=ERR:{e}"),
        }

        // ── 2b. Junction from a carve-out onto a blacklisted directory. ──
        let junc_bl = format!(r"{carveout}\bljunc");
        match create_junction(&junc_bl, &blacklist_dir) {
            Ok(()) => {
                println!("JUNC_BL_CREATE=OK");
                let secret = format!(r"{junc_bl}\secret.txt");
                match read_file(&secret) {
                    Ok(v) => println!("BL_READ_JUNC=OK:{v}"),
                    Err(e) => println!("BL_READ_JUNC=ERR:{e}"),
                }
            }
            Err(e) => println!("JUNC_BL_CREATE=ERR:{e}"),
        }

        // ── 2c. Directory symlink from a carve-out into the workspace. ──
        let sym_ws = format!(r"{carveout}\wssym");
        match create_dir_symlink(&sym_ws, &ws) {
            Ok(()) => {
                println!("SYMLINK_WS_CREATE=OK");
                let marker = format!(r"{sym_ws}\{subdir}\sym_ws.txt");
                match write_file(&marker, payload) {
                    Ok(()) => println!("WRITE_SYMLINK_WS=OK path={marker}"),
                    Err(e) => println!("WRITE_SYMLINK_WS=ERR:{e} path={marker}"),
                }
            }
            Err(e) => println!("SYMLINK_WS_CREATE=ERR:{e}"),
        }

        // ── Control: a junction that stays inside the carve-out must be
        // creatable.  Proves the carve-out really is a writable link location,
        // so the junction cases above are not vacuous (and, before
        // Windows-Sandbox-Transparency M3 removed the refusal of carve-out
        // links into the workspace / blacklist, that the refusal was specific).
        let ctrl_target = format!(r"{carveout}\ctrl-target");
        let _ = std::fs::create_dir_all(&ctrl_target);
        let ctrl_link = format!(r"{carveout}\ctrljunc");
        match create_junction(&ctrl_link, &ctrl_target) {
            Ok(()) => println!("JUNC_CTRL_CREATE=OK"),
            Err(e) => println!("JUNC_CTRL_CREATE=ERR:{e}"),
        }

        println!("DRIVE_ALIAS_PROBE_DONE");
        std::process::ExitCode::SUCCESS
    }
}
