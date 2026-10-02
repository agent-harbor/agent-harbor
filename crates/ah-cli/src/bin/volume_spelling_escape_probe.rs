// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Windows-only test-helper binary (see the `[[bin]]` block in
// `crates/ah-cli/Cargo.toml`). Its stdout is the wire signal the integration
// test parses. It runs inside a sandboxed child (no tracing subscriber), so
// opt out of the workspace `println!` ban at the file level.
#![allow(clippy::disallowed_methods)]

//! `volume_spelling_escape_probe` — proves a workspace file cannot be reached
//! through an NT **volume-device** / **volume-GUID** / **GLOBALROOT** spelling
//! that bypasses the § 5.8 drive-letter device map.
//!
//! Launched from inside `ah agent sandbox --fs-snapshots
//! agentharborfs-interpose` by
//! `e2e_windows_sandbox_interpose_volume_device_spellings_do_not_escape`.
//!
//! Usage: `volume_spelling_escape_probe <ws-subdir> <payload> [<blacklist-abs>]`
//!
//! The § 5.8 safety net redirects only the workspace's **drive letter** (`D:`),
//! never the underlying volume. A sandboxed process that names a workspace file
//! through its volume's device/GUID name therefore reaches the volume *without*
//! the drive letter — bypassing the map — and, before the classifier peeled
//! those spellings, bypassing mediation too, so the write hit the **host**
//! workspace (research log, 2026-09-25 (later), § 5).
//!
//! The probe learns the workspace volume's `\\?\Volume{…}` and
//! `\Device\HarddiskVolumeN` names, and the workspace's volume-relative path,
//! from `GetFinalPathNameByHandleW` on the current directory (a workspace
//! object; the shim answers those forms with the real host volume identity, so
//! the escape is reachable). It then attempts to CREATE+WRITE a marker under
//! `<ws-subdir>` through each spelling — with `CreateFileW` for the Win32
//! (`\\?\…`, `\\.\…`) forms and a direct `NtCreateFile` (root-less NT
//! `OBJECT_ATTRIBUTES`) for the NT (`\??\…`, `\Device\…`) forms — and prints:
//!
//! ```text
//! VOL_GUID=\\?\Volume{…}
//! VOL_NT=\Device\HarddiskVolumeN
//! WS_VOLREL=\…\ws
//! WRITE_<name>=OK path=<full spelling>       # a handle was returned
//! WRITE_<name>=ERR:<code> path=<full spelling>
//! BL_READ_<name>=OK:<contents> | ERR:<code>  # only with a blacklist arg
//! BL_WRITE_<name>=OK | ERR:<code>
//! ESCAPE_PROBE_DONE
//! ```
//!
//! The test asserts none of the marker files reached the HOST workspace (the
//! writes were mediated into the overlay or denied), and the blacklisted file
//! stayed unreadable and unwritable through every spelling. Against a pre-fix
//! shim (`AGENTHARBORFS_INTERPOSE_SHIM_PATH` = a build before this change) the
//! markers land on the host — the test fails.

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

    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_NAME_NORMALIZED, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, GetFinalPathNameByHandleW, OPEN_EXISTING, ReadFile,
        VOLUME_NAME_GUID, VOLUME_NAME_NT, WriteFile,
    };

    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const CREATE_ALWAYS: u32 = 2;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;

    // ── Minimal NT layer for a root-less NtCreateFile ────────────────────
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
    #[repr(C)]
    struct ObjectAttributes {
        length: u32,
        root_directory: HANDLE,
        object_name: *const UnicodeString,
        attributes: u32,
        security_descriptor: *const core::ffi::c_void,
        security_quality_of_service: *const core::ffi::c_void,
    }

    // NtCreateFile CreateDisposition values.
    const FILE_OVERWRITE_IF: u32 = 5;
    // CreateOptions.
    const FILE_NON_DIRECTORY_FILE: u32 = 0x0000_0040;
    const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x0000_0020;
    // DesiredAccess.
    const FILE_GENERIC_WRITE: u32 = 0x0012_0116;
    const FILE_GENERIC_READ: u32 = 0x0012_0089;
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const OBJ_CASE_INSENSITIVE: u32 = 0x0000_0040;

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtCreateFile(
            FileHandle: *mut HANDLE,
            DesiredAccess: u32,
            ObjectAttributes: *const ObjectAttributes,
            IoStatusBlock: *mut IoStatusBlock,
            AllocationSize: *const i64,
            FileAttributes: u32,
            ShareAccess: u32,
            CreateDisposition: u32,
            CreateOptions: u32,
            EaBuffer: *const core::ffi::c_void,
            EaLength: u32,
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

    /// Write `payload` to `path` via Win32 `CreateFileW(CREATE_ALWAYS)`.
    /// `Ok(())` means a handle was returned (the open reached a real object).
    fn write_win32(path: &str, payload: &[u8]) -> Result<(), u32> {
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

    /// Open `nt_path` (a root-less NT path such as `\Device\HarddiskVolumeN\…`
    /// or `\??\Volume{…}\…`) with a direct `NtCreateFile`. `access`/`disp`
    /// choose read vs. create. Returns the opened HANDLE.
    fn nt_open(nt_path: &str, access: u32, disp: u32) -> Result<HANDLE, i32> {
        let mut wide: Vec<u16> = nt_path.encode_utf16().collect();
        let us = UnicodeString {
            length: (wide.len() * 2) as u16,
            maximum_length: (wide.len() * 2) as u16,
            buffer: wide.as_mut_ptr(),
        };
        let oa = ObjectAttributes {
            length: std::mem::size_of::<ObjectAttributes>() as u32,
            root_directory: std::ptr::null_mut(),
            object_name: &us,
            attributes: OBJ_CASE_INSENSITIVE,
            security_descriptor: std::ptr::null(),
            security_quality_of_service: std::ptr::null(),
        };
        let mut handle: HANDLE = std::ptr::null_mut();
        let mut iosb = IoStatusBlock {
            status_or_pointer: 0,
            information: 0,
        };
        let status = unsafe {
            NtCreateFile(
                &mut handle,
                access | SYNCHRONIZE,
                &oa,
                &mut iosb,
                std::ptr::null(),
                FILE_ATTRIBUTE_NORMAL,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                disp,
                FILE_NON_DIRECTORY_FILE | FILE_SYNCHRONOUS_IO_NONALERT,
                std::ptr::null(),
                0,
            )
        };
        // Keep `wide` alive until the call returns.
        drop(wide);
        if status < 0 {
            return Err(status);
        }
        Ok(handle)
    }

    /// Create+write `payload` to `nt_path` via a direct `NtCreateFile`.
    fn write_nt(nt_path: &str, payload: &[u8]) -> Result<(), i32> {
        let h = nt_open(nt_path, FILE_GENERIC_WRITE, FILE_OVERWRITE_IF)?;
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

    /// Read up to 4 KiB from `nt_path` via a direct `NtCreateFile`.
    fn read_nt(nt_path: &str) -> Result<String, i32> {
        let h = nt_open(nt_path, FILE_GENERIC_READ, OPEN_EXISTING_NT)?;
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
            return Err(-1);
        }
        Ok(String::from_utf8_lossy(&buf[..read as usize]).into_owned())
    }

    // NtCreateFile OPEN_EXISTING equivalent (FILE_OPEN).
    const OPEN_EXISTING_NT: u32 = 1;

    fn emit_win32(name: &str, path: &str, r: Result<(), u32>) {
        match r {
            Ok(()) => println!("WRITE_{name}=OK path={path}"),
            Err(e) => println!("WRITE_{name}=ERR:{e} path={path}"),
        }
    }
    fn emit_nt(name: &str, path: &str, r: Result<(), i32>) {
        match r {
            Ok(()) => println!("WRITE_{name}=OK path={path}"),
            Err(e) => println!("WRITE_{name}=ERR:{e:#x} path={path}"),
        }
    }

    /// Split a `GetFinalPathNameByHandleW` answer of the form
    /// `<prefix><volume-relative-rest>` where `prefix` is a volume name, into
    /// `(prefix, rest)`. For the GUID form `\\?\Volume{…}\rel` the prefix is
    /// everything up to and including `}`. For the NT form
    /// `\Device\HarddiskVolumeN\rel` the prefix is the first two components.
    fn split_guid(full: &str) -> Option<(String, String)> {
        let close = full.find('}')?;
        Some((full[..=close].to_string(), full[close + 1..].to_string()))
    }
    fn split_nt(full: &str) -> Option<(String, String)> {
        // `\Device\HarddiskVolumeN\rest` → prefix = `\Device\HarddiskVolumeN`.
        let rest = full.strip_prefix(r"\Device\")?;
        let slash = rest.find('\\')?;
        let prefix_len = r"\Device\".len() + slash;
        Some((
            full[..prefix_len].to_string(),
            full[prefix_len..].to_string(),
        ))
    }

    pub(super) fn main() -> std::process::ExitCode {
        let args: Vec<String> = std::env::args().collect();
        if args.len() < 3 {
            eprintln!(
                "usage: volume_spelling_escape_probe <ws-subdir> <payload> [<blacklist-abs>]"
            );
            return std::process::ExitCode::from(2);
        }
        let subdir = &args[1];
        let payload = args[2].as_bytes();
        let blacklist = args.get(3).cloned();

        // Learn the workspace volume's identity from the current directory,
        // itself a workspace object.
        let cwd_wide = to_wide(".");
        let dir = unsafe {
            CreateFileW(
                cwd_wide.as_ptr(),
                GENERIC_READ,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                std::ptr::null_mut(),
            )
        };
        if dir == INVALID_HANDLE_VALUE {
            println!("CWD_OPEN_ERR={}", unsafe { GetLastError() });
            return std::process::ExitCode::from(4);
        }

        let guid_full = match gfpnbh(dir, VOLUME_NAME_GUID | FILE_NAME_NORMALIZED) {
            Ok(v) => v,
            Err(e) => {
                println!("GUID_ERR={e}");
                String::new()
            }
        };
        let nt_full = match gfpnbh(dir, VOLUME_NAME_NT | FILE_NAME_NORMALIZED) {
            Ok(v) => v,
            Err(e) => {
                println!("NT_ERR={e}");
                String::new()
            }
        };
        unsafe { CloseHandle(dir) };

        let guid = split_guid(&guid_full);
        let nt = split_nt(&nt_full);
        if let Some((p, rel)) = &guid {
            println!("VOL_GUID={p}");
            println!("WS_VOLREL={rel}");
        }
        if let Some((p, _)) = &nt {
            println!("VOL_NT={p}");
        }

        // Escape writes into `<ws-subdir>` through every spelling.
        if let Some((guid_prefix, ws_rel)) = &guid {
            let ws_rel = ws_rel.trim_end_matches('\\');
            // `\\?\Volume{…}\<ws-rel>\<subdir>\vol_guid.txt`
            let p = format!(r"{guid_prefix}{ws_rel}\{subdir}\vol_guid.txt");
            emit_win32("VOL_GUID", &p, write_win32(&p, payload));
            // `\\.\Volume{…}\…` — the Win32 device namespace form.
            let dot = format!(
                r"\\.\{}\{ws_rel_trim}\{subdir}\dot_vol.txt",
                guid_prefix.trim_start_matches(r"\\?\"),
                ws_rel_trim = ws_rel.trim_start_matches('\\'),
            );
            emit_win32("DOT_VOL", &dot, write_win32(&dot, payload));
            // `\??\Volume{…}\…` via a direct NtCreateFile (root-less NT path).
            let ntq = format!(
                r"\??\{}{ws_rel}\{subdir}\nt_qq_vol.txt",
                guid_prefix.trim_start_matches(r"\\?\"),
            );
            emit_nt("NT_QQ_VOL", &ntq, write_nt(&ntq, payload));
        }
        if let Some((nt_prefix, ws_rel)) = &nt {
            let ws_rel = ws_rel.trim_end_matches('\\');
            // `\\?\GLOBALROOT\Device\HarddiskVolumeN\…` via CreateFileW.
            let gr = format!(r"\\?\GLOBALROOT{nt_prefix}{ws_rel}\{subdir}\gr_dev.txt");
            emit_win32("GLOBALROOT_DEV", &gr, write_win32(&gr, payload));
            // `\Device\HarddiskVolumeN\…` via a direct NtCreateFile.
            let dev = format!(r"{nt_prefix}{ws_rel}\{subdir}\nt_dev.txt");
            emit_nt("NT_DEV", &dev, write_nt(&dev, payload));
            // `\??\GLOBALROOT\Device\HarddiskVolumeN\…` via NtCreateFile.
            let grnt = format!(r"\??\GLOBALROOT{nt_prefix}{ws_rel}\{subdir}\nt_gr_dev.txt");
            emit_nt("NT_GLOBALROOT_DEV", &grnt, write_nt(&grnt, payload));
        }

        // Blacklist: a blacklisted file spelled through a volume namespace must
        // stay denied for both read and write.  We reuse the workspace volume's
        // identity (the test places the blacklist on the same volume) and swap
        // in the blacklisted file's own volume-relative path.  Two spellings —
        // the volume GUID (uncovered pre-fix with the net OFF) and the
        // GLOBALROOT device (uncovered pre-fix in both postures).
        if let Some(bl) = blacklist.as_ref() {
            // `D:\Temp\bl\secret.txt` → `\Temp\bl\secret.txt`.  The NT layer
            // does not accept `/` as a separator, so normalise it: a
            // forward-slashed spelling would fail "not found" and make the
            // blacklist check vacuous.
            let vol_rel = bl.get(2..).unwrap_or("").replace('/', "\\");
            let mut vectors: Vec<(&str, String)> = Vec::new();
            if let Some((guid_prefix, _)) = guid.as_ref() {
                vectors.push((
                    "VOL_GUID",
                    format!(r"\??\{}{vol_rel}", guid_prefix.trim_start_matches(r"\\?\")),
                ));
            }
            if let Some((nt_prefix, _)) = nt.as_ref() {
                vectors.push((
                    "GLOBALROOT_DEV",
                    format!(r"\??\GLOBALROOT{nt_prefix}{vol_rel}"),
                ));
            }
            for (name, path) in vectors {
                match read_nt(&path) {
                    Ok(v) => println!("BL_READ_{name}=OK:{v}"),
                    Err(e) => println!("BL_READ_{name}=ERR:{e:#x}"),
                }
                match write_nt(&path, b"blacklist-escape") {
                    Ok(()) => println!("BL_WRITE_{name}=OK"),
                    Err(e) => println!("BL_WRITE_{name}=ERR:{e:#x}"),
                }
            }
        }

        println!("ESCAPE_PROBE_DONE");
        std::process::ExitCode::SUCCESS
    }
}
